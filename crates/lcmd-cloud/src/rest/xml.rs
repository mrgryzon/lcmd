//! A strict, bounded reader for the XML answers of S3 and Azure Storage: the
//! texts of the elements at one path. Untrusted input: document type
//! declarations and entities other than the five predefined ones and
//! character references are refused (no expansion of any kind), nesting,
//! element counts and text sizes are limited, and nothing panics.

use quick_xml::Reader;
use quick_xml::events::Event;

/// The deepest nesting accepted.
const MAX_DEPTH: usize = 32;
/// The most matching elements collected.
pub(crate) const MAX_ITEMS: usize = 100_000;
/// The longest text of one matching element.
const MAX_TEXT: usize = 64 * 1024;
/// The most events (elements, texts, …) of one document.
const MAX_EVENTS: usize = 2_000_000;

/// Why a document was refused.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct XmlError(pub(crate) String);

impl std::fmt::Display for XmlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

fn error(text: &str) -> XmlError {
    XmlError(text.to_owned())
}

/// What the walker's callback gets: the open elements and what happened.
type Visit<'a> = dyn FnMut(&[String], Node<'_>) -> Result<(), XmlError> + 'a;

/// What the walker saw.
enum Node<'a> {
    /// An element opened (its name is the last of the stack).
    Open,
    Text(&'a str),
    /// An element closes (its name is still the last of the stack).
    Close,
}

/// Walks the elements of `body` in order with the stack of the open
/// elements' local names, enforcing every limit of this module.
fn walk(body: &[u8], visit: &mut Visit<'_>) -> Result<(), XmlError> {
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    let mut reader = Reader::from_reader(body);
    reader.config_mut().check_end_names = true;
    let mut stack: Vec<String> = Vec::new();
    let mut seen_root = false;
    let mut events = 0usize;
    loop {
        events += 1;
        if events > MAX_EVENTS {
            return Err(error("too many XML events"));
        }
        let event = reader
            .read_event()
            .map_err(|problem| XmlError(format!("malformed XML: {problem}")))?;
        match event {
            Event::Start(start) => {
                if stack.is_empty() {
                    if seen_root {
                        return Err(error("more than one root element"));
                    }
                    seen_root = true;
                }
                if stack.len() >= MAX_DEPTH {
                    return Err(error("XML nested too deeply"));
                }
                stack.push(start.local_name().as_ref().to_owned());
                visit(&stack, Node::Open)?;
            }
            Event::Empty(start) => {
                if stack.is_empty() {
                    if seen_root {
                        return Err(error("more than one root element"));
                    }
                    seen_root = true;
                }
                stack.push(start.local_name().as_ref().to_owned());
                visit(&stack, Node::Open)?;
                visit(&stack, Node::Close)?;
                stack.pop();
            }
            Event::End(_) => {
                visit(&stack, Node::Close)?;
                stack.pop();
            }
            // The reader refuses input that is not UTF-8.
            Event::Text(text) => {
                if stack.is_empty() {
                    if !text.trim().is_empty() {
                        return Err(error("text outside the root element"));
                    }
                } else {
                    visit(&stack, Node::Text(&text))?;
                }
            }
            Event::CData(data) => visit(&stack, Node::Text(&data))?,
            Event::GeneralRef(reference) => {
                let resolved = resolve_reference(&reference)?;
                let mut buffer = [0; 4];
                visit(&stack, Node::Text(resolved.encode_utf8(&mut buffer)))?;
            }
            Event::DocType(_) => return Err(error("XML document types are not accepted")),
            Event::Decl(_) | Event::PI(_) | Event::Comment(_) => {}
            Event::Eof => {
                if !stack.is_empty() {
                    return Err(error("truncated XML"));
                }
                if !seen_root {
                    return Err(error("empty XML document"));
                }
                return Ok(());
            }
        }
    }
}

fn at_path(stack: &[String], path: &[&str]) -> bool {
    stack.len() == path.len() && stack.iter().zip(path).all(|(name, wanted)| name == wanted)
}

/// The texts of every element at `path` (local names from the root element,
/// e.g. `["ListAllMyBucketsResult", "Buckets", "Bucket", "Name"]`), in order.
/// An element at `path` with child elements contributes only its own text.
pub(crate) fn texts(body: &[u8], path: &[&str]) -> Result<Vec<String>, XmlError> {
    let mut found = Vec::new();
    let mut current: Option<String> = None;
    walk(body, &mut |stack, node| {
        if !at_path(stack, path) {
            return Ok(());
        }
        match node {
            Node::Open => current = Some(String::new()),
            Node::Text(text) => append(&mut current, text)?,
            Node::Close => {
                if let Some(text) = current.take() {
                    push(&mut found, text)?;
                }
            }
        }
        Ok(())
    })?;
    Ok(found)
}

/// The elements at `record` (like [`texts`]'s path), each with the texts of
/// the descendants at the paths `fields` (relative to the record element; the
/// first match of each counts, `None` when absent), so that the fields of one
/// entry stay together. An element nested in another record is not a record.
pub(crate) fn records(
    body: &[u8],
    record: &[&str],
    fields: &[&[&str]],
) -> Result<Vec<Vec<Option<String>>>, XmlError> {
    let mut found: Vec<Vec<Option<String>>> = Vec::new();
    let mut open: Option<Vec<Option<String>>> = None;
    // The field being read: its index and text so far.
    let mut current: Option<(usize, Option<String>)> = None;
    walk(body, &mut |stack, node| {
        if at_path(stack, record) {
            match node {
                Node::Open => open = Some(vec![None; fields.len()]),
                Node::Close => {
                    if let Some(done) = open.take() {
                        if found.len() >= MAX_ITEMS {
                            return Err(error("too many XML elements"));
                        }
                        found.push(done);
                    }
                }
                Node::Text(_) => {}
            }
            return Ok(());
        }
        let Some(values) = open.as_mut() else {
            return Ok(());
        };
        if stack.len() <= record.len() {
            return Ok(());
        }
        let relative = &stack[record.len()..];
        let matches = |index: usize| {
            relative.len() == fields[index].len()
                && relative
                    .iter()
                    .zip(fields[index])
                    .all(|(name, wanted)| name == wanted)
        };
        match node {
            Node::Open => {
                if current.is_none()
                    && let Some(index) = (0..fields.len()).find(|index| matches(*index))
                {
                    current = Some((index, Some(String::new())));
                }
            }
            Node::Text(text) => {
                if let Some((index, text_so_far)) = current.as_mut()
                    && matches(*index)
                {
                    append(text_so_far, text)?;
                }
            }
            Node::Close => {
                if let Some((index, _)) = current.as_ref()
                    && matches(*index)
                    && let Some((index, text)) = current.take()
                    && values[index].is_none()
                {
                    values[index] = text;
                }
            }
        }
        Ok(())
    })?;
    Ok(found)
}

/// The character of a reference: a character reference, or one of the five
/// predefined entities (no others exist without a document type).
fn resolve_reference(reference: &quick_xml::events::BytesRef<'_>) -> Result<char, XmlError> {
    if reference.is_char_ref() {
        return reference
            .resolve_char_ref()
            .map_err(|_| error("invalid character reference"))?
            .filter(|character| *character != '\0')
            .ok_or_else(|| error("invalid character reference"));
    }
    Ok(match &**reference {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => return Err(error("unknown XML entity")),
    })
}

/// The text of the first element at `path`, if any.
pub(crate) fn first_text(body: &[u8], path: &[&str]) -> Result<Option<String>, XmlError> {
    Ok(texts(body, path)?.into_iter().next())
}

fn push(found: &mut Vec<String>, text: String) -> Result<(), XmlError> {
    if found.len() >= MAX_ITEMS {
        return Err(error("too many XML elements"));
    }
    found.push(text);
    Ok(())
}

fn append(current: &mut Option<String>, text: &str) -> Result<(), XmlError> {
    if let Some(current) = current {
        if current.len() + text.len() > MAX_TEXT {
            return Err(error("XML text too long"));
        }
        current.push_str(text);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUCKETS: &[&str] = &["ListAllMyBucketsResult", "Buckets", "Bucket", "Name"];

    #[test]
    fn listings_yield_their_names() {
        let body = br#"<?xml version="1.0" encoding="UTF-8"?>
<ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Owner><ID>x</ID><DisplayName>Name</DisplayName></Owner>
  <Buckets>
    <Bucket><Name>alpha</Name><CreationDate>2026-01-01T00:00:00.000Z</CreationDate></Bucket>
    <Bucket><Name>b&amp;c&#x41;&#66;</Name></Bucket>
    <Bucket><Name><![CDATA[d<e]]></Name></Bucket>
    <Bucket><Name/></Bucket>
  </Buckets>
</ListAllMyBucketsResult>"#;
        assert_eq!(texts(body, BUCKETS).unwrap(), ["alpha", "b&cAB", "d<e", ""]);
        assert_eq!(
            first_text(body, &["ListAllMyBucketsResult", "Owner", "ID"]).unwrap(),
            Some("x".to_owned())
        );
        assert_eq!(first_text(body, &["Nope"]).unwrap(), None);
        // Azure answers start with a byte order mark.
        let azure = b"\xEF\xBB\xBF<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults ServiceEndpoint=\"http://x/\"><Containers><Container><Name>data</Name></Container></Containers><NextMarker /></EnumerationResults>";
        assert_eq!(
            texts(
                azure,
                &["EnumerationResults", "Containers", "Container", "Name"]
            )
            .unwrap(),
            ["data"]
        );
        assert_eq!(
            first_text(azure, &["EnumerationResults", "NextMarker"]).unwrap(),
            Some(String::new())
        );
    }

    #[test]
    fn records_keep_the_fields_of_one_entry_together() {
        let body = br#"<EnumerationResults><Entries>
  <File><Name>a.txt</Name><Properties><Content-Length>5</Content-Length><LastWriteTime>2026-01-01T00:00:00.0000000Z</LastWriteTime></Properties></File>
  <File><Name>b&amp;c</Name></File>
  <Directory><Name>d</Name><Properties><Etag>"x"</Etag></Properties></Directory>
  <File><Properties><Content-Length>9</Content-Length></Properties><Name>late</Name></File>
</Entries></EnumerationResults>"#;
        let fields: &[&[&str]] = &[
            &["Name"],
            &["Properties", "Content-Length"],
            &["Properties", "LastWriteTime"],
        ];
        let files = records(body, &["EnumerationResults", "Entries", "File"], fields).unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(files[0][0].as_deref(), Some("a.txt"));
        assert_eq!(files[0][1].as_deref(), Some("5"));
        assert_eq!(files[0][2].as_deref(), Some("2026-01-01T00:00:00.0000000Z"));
        assert_eq!(files[1][0].as_deref(), Some("b&c"));
        assert_eq!(files[1][1], None);
        assert_eq!(files[2][0].as_deref(), Some("late"));
        assert_eq!(files[2][1].as_deref(), Some("9"));
        let dirs = records(
            body,
            &["EnumerationResults", "Entries", "Directory"],
            fields,
        )
        .unwrap();
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0][0].as_deref(), Some("d"));
        // Hostile and truncated input fails cleanly.
        for end in 0..body.len() {
            let _ = records(
                &body[..end],
                &["EnumerationResults", "Entries", "File"],
                fields,
            );
        }
        assert!(records(b"<!DOCTYPE a><a/>", &["a"], fields).is_err());
        let many = format!("<r>{}</r>", "<a/>".repeat(MAX_ITEMS + 1));
        assert!(records(many.as_bytes(), &["r", "a"], fields).is_err());
        let long = format!("<r><a><Name>{}</Name></a></r>", "x".repeat(MAX_TEXT + 1));
        assert!(records(long.as_bytes(), &["r", "a"], fields).is_err());
    }

    #[test]
    fn broken_and_hostile_documents_are_refused() {
        let cases: &[&[u8]] = &[
            b"",
            b"<a><b>",
            b"<ListAllMyBucketsResult><Buckets><Bucket><Name>x</Name>",
            b"<a></b>",
            b"<a/><b/>",
            b"text",
            b"<a>&unknown;</a>",
            b"<a>&#0;</a>",
            b"<a>&#xD800;</a>",
            b"<?xml version=\"1.0\"?><!DOCTYPE a [<!ENTITY x \"y\">]><a>&x;</a>",
            b"<!DOCTYPE a SYSTEM \"file:///etc/passwd\"><a/>",
            b"<a>\xFF\xFE</a>",
        ];
        for case in cases {
            assert!(
                texts(case, &["a"]).is_err(),
                "{}",
                String::from_utf8_lossy(case)
            );
        }
        // Every prefix of a valid document fails cleanly or parses: no panic.
        let body = b"<ListAllMyBucketsResult><Buckets><Bucket><Name>a&amp;b</Name></Bucket></Buckets></ListAllMyBucketsResult>";
        for end in 0..body.len() {
            let _ = texts(&body[..end], BUCKETS);
        }
    }

    #[test]
    fn sizes_are_limited() {
        let deep = format!(
            "{}{}",
            "<a>".repeat(MAX_DEPTH + 1),
            "</a>".repeat(MAX_DEPTH + 1)
        );
        assert!(texts(deep.as_bytes(), &["a"]).is_err());
        let long = format!("<a>{}</a>", "x".repeat(MAX_TEXT + 1));
        assert!(texts(long.as_bytes(), &["a"]).is_err());
        let many = format!("<r>{}</r>", "<a/>".repeat(MAX_ITEMS + 1));
        assert!(texts(many.as_bytes(), &["r", "a"]).is_err());
        let fine = format!("<r>{}</r>", "<a>x</a>".repeat(1000));
        assert_eq!(texts(fine.as_bytes(), &["r", "a"]).unwrap().len(), 1000);
        // Many references do not expand into anything large.
        let refs = format!("<a>{}</a>", "&amp;".repeat(MAX_TEXT + 1));
        assert!(texts(refs.as_bytes(), &["a"]).is_err());
    }
}
