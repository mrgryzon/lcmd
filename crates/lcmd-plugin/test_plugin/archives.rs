//! The archive types of the test plugin. An archive is a JSON object that says
//! itself what the plugin answers, so that a test can have any behaviour, also a
//! wrong one:
//!
//! - `members`: the members as the protocol has them; `folders`: those of deferred
//!   folders, by id;
//! - `data`: by id of a file `text`, sent `repeat` times, and what comes `then`:
//!   `crash`, `hang`, `fail` (the default is a proper end);
//! - `password`: for the members with `encrypted`, and with `secret_names` for the
//!   list;
//! - `list`: `endless`, `empty` (endless empty messages), `crash`, `hang`, `fail`;
//! - `check`: the answer of `archive.check`;
//! - `parts`: sent as they are, instead of the answer to `archive.extract`;
//! - `write`: how `archive.write` goes wrong: `crash`, `hang` or `fail` in the middle
//!   of the file, `slow` (goes on until it is cancelled), `space` (no room), `nothing`
//!   (no file), `folder` (one instead of the file), `cut` (half of it), `lose` (a member
//!   that stays), `keep` (what goes), `grow` (a member nobody asked for), `short` (an
//!   added file), `open` (nothing is encrypted), `silent` (no password is asked for);
//!   for a new archive it is the text of the file `write` in it;
//! - `log`: a file that gets a line for every request.
//!
//! `tests/python/test_plugin.py` does the same.

use std::io::{BufReader, Read as _, Write as _};

use lcmd_plugin::archive::{
    Addition, Archive, Archives, Change, Extract, Member, MemberSender, Target, Write,
};
use lcmd_plugin::{ErrorCode, ErrorReply, Request, Value, from_value, json};

use super::{number, sleep_for_ever};

pub struct Boxes;

fn failed(text: impl std::fmt::Display) -> ErrorReply {
    ErrorReply::new(ErrorCode::InvalidData, text.to_string())
}

fn act(what: &Value) -> Result<(), ErrorReply> {
    match what.as_str() {
        Some("crash") => {
            eprintln!("the archive made me crash");
            std::process::exit(3);
        }
        Some("hang") => sleep_for_ever(),
        Some("fail") => Err(failed("the box is broken")),
        _ => Ok(()),
    }
}

fn open(archive: &Archive<'_>, line: &str) -> Result<Value, ErrorReply> {
    let mut text = String::new();
    if let Some(path) = &archive.source.path {
        text = std::fs::read_to_string(path)?;
    } else {
        BufReader::new(archive.file()).read_to_string(&mut text)?;
    }
    let content: Value = serde_json::from_str(&text).map_err(failed)?;
    if let Some(log) = content["log"].as_str() {
        let path = archive.source.path.as_deref().unwrap_or("-");
        let mut log = std::fs::File::options()
            .append(true)
            .create(true)
            .open(log)?;
        log.write_all(format!("{line}\t{path}\n").as_bytes())?;
    }
    Ok(content)
}

fn unlock(archive: &Archive<'_>, content: &Value) -> Result<(), ErrorReply> {
    archive.unlock(|password| Ok((content["password"] == password).then_some(())))
}

fn send(
    archive: &Archive<'_>,
    request: &Request,
    content: &Value,
    id: &str,
) -> Result<(), ErrorReply> {
    let data = &content["data"][id];
    let secret = content["members"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|member| member["id"] == id && member["encrypted"] == true);
    if secret || data["ask"] == true {
        unlock(archive, content)?;
    }
    let text = data["text"].as_str().unwrap_or_default();
    for _ in 0..data["repeat"].as_u64().unwrap_or(1) {
        request.send(text.as_bytes())?;
    }
    act(&data["then"])
}

impl Archives for Boxes {
    fn check(&self, archive: &Archive<'_>, head: &[u8], tail: &[u8]) -> Result<bool, ErrorReply> {
        let content = open(archive, "check")?;
        act(&content["check"])?;
        Ok(content["check"] != false && head.starts_with(b"{") && tail.ends_with(b"}"))
    }

    fn list(
        &self,
        archive: &Archive<'_>,
        folder: Option<&str>,
        members: &mut MemberSender<'_>,
    ) -> Result<(), ErrorReply> {
        let content = open(archive, &format!("list {}", folder.unwrap_or_default()))?;
        if content["secret_names"] == true {
            unlock(archive, &content)?;
        }
        match content["list"].as_str() {
            Some("endless") => {
                for number in 0_u64.. {
                    members.add(&Member::file(&format!("file {number}"), number, 1))?;
                }
            }
            Some("empty") => loop {
                archive.request.partial(json!({ "members": [] }))?;
            },
            _ => {}
        }
        let list = folder.map_or(&content["members"], |id| &content["folders"][id]);
        for member in list.as_array().into_iter().flatten() {
            members.add(&from_value(member.clone()).map_err(failed)?)?;
        }
        act(&content["list"])
    }

    fn read(&self, archive: &Archive<'_>, member: &str) -> Result<(), ErrorReply> {
        let content = open(archive, &format!("read {member}"))?;
        send(archive, archive.request, &content, member)
    }

    fn extract(&self, archive: &Archive<'_>, output: &mut Extract<'_>) -> Result<(), ErrorReply> {
        let content = open(archive, "extract")?;
        if let Some(parts) = content["parts"].as_array() {
            for part in parts {
                match part.as_str() {
                    Some(data) => archive.request.send(data.as_bytes())?,
                    None => archive.request.partial(part.clone())?,
                }
            }
            return Ok(());
        }
        for member in content["members"].as_array().into_iter().flatten() {
            if output.is_complete() {
                break;
            }
            let Some(id) = member["id"].as_str().filter(|id| output.wants(id)) else {
                continue;
            };
            if number(member, "size") == 0 {
                continue;
            }
            output.begin(id)?;
            match send(archive, archive.request, &content, id) {
                Ok(()) => output.done(id)?,
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => output.fail(id, error)?,
            }
        }
        Ok(())
    }

    fn write(&self, write: &mut Write<'_>) -> Result<(), ErrorReply> {
        let mut content = match &write.archive {
            Some(archive) => open(archive, "write")?,
            None => json!({ "box": 1, "members": [], "data": {}, "next": 0 }),
        };
        let mut done = 0;
        while let Some(change) = write.next_change()? {
            match change {
                Change::Delete(target) => remove(&mut content, &target),
                Change::Rename(renaming) => {
                    for member in members(&mut content) {
                        if is(member, &renaming.target) {
                            member["name"] = json!(renaming.to);
                        }
                    }
                }
                Change::Add(addition) => {
                    done += addition.size.unwrap_or(0);
                    add(&mut content, addition, write.params.encrypt)?;
                    write.progress(done)?;
                }
            }
        }
        let fault = content["write"].as_str().unwrap_or_default().to_owned();
        if write.params.encrypt && fault != "silent" {
            let password = write.password()?;
            if content["password"]
                .as_str()
                .is_some_and(|old| old != password)
            {
                return Err(ErrorReply::new(ErrorCode::WrongPassword, "wrong password"));
            }
            content["password"] = json!(password);
        }
        if let Some(level) = write.params.level {
            content["level"] = json!(level);
        }
        store(&mut content, write, &fault)
    }
}

fn members(content: &mut Value) -> impl Iterator<Item = &mut Value> {
    content["members"].as_array_mut().into_iter().flatten()
}

/// The id tells members apart; those without one have their names.
fn is(member: &Value, target: &Target) -> bool {
    match &target.id {
        Some(id) => member["id"] == *id,
        None => member["id"].is_null() && member["name"] == target.name,
    }
}

fn remove(content: &mut Value, target: &Target) {
    if content["write"] != "keep"
        && let Some(members) = content["members"].as_array_mut()
    {
        members.retain(|member| !is(member, target));
    }
}

fn add(content: &mut Value, addition: Addition, encrypt: bool) -> Result<(), ErrorReply> {
    if addition.replace {
        let target = Target {
            name: addition.name.clone(),
            id: addition.id.clone(),
            folder: false,
        };
        remove(content, &target);
    }
    let next = number(content, "next");
    content["next"] = json!(next + 1);
    let id = format!("new {next}");
    let mut member = json!({ "name": addition.name, "id": id });
    if let Some(modified) = addition.modified {
        member["modified"] = json!(modified);
    }
    if let Some(mode) = addition.mode {
        member["mode"] = json!(mode);
    }
    if addition.folder {
        member["folder"] = json!(true);
    } else if let Some(target) = addition.link {
        member["link"] = json!(target);
    } else {
        let text = std::fs::read_to_string(addition.path.unwrap_or_default())?;
        if addition.name == "write" {
            content["write"] = json!(text);
        }
        member["size"] = json!(text.len());
        if encrypt && content["write"] != "open" {
            member["encrypted"] = json!(true);
        }
        content["data"][&id] = json!({ "text": text });
    }
    if let Some(members) = content["members"].as_array_mut() {
        members.push(member);
    }
    Ok(())
}

fn store(content: &mut Value, write: &Write<'_>, fault: &str) -> Result<(), ErrorReply> {
    if let Some(members) = content["members"].as_array_mut() {
        match fault {
            "lose" => drop(members.remove(0)),
            "grow" => members.push(json!({ "name": "more", "id": "more", "size": 0 })),
            "short" => {
                if let Some(last) = members.last_mut() {
                    last["size"] = json!(1);
                }
            }
            _ => {}
        }
    }
    let output = write.output();
    match fault {
        "nothing" => return Ok(()),
        "folder" => return Ok(std::fs::create_dir(output)?),
        _ => {}
    }
    let mut file = std::fs::File::create_new(output)?;
    let bytes = content.to_string().into_bytes();
    let (first, second) = bytes.split_at(bytes.len() / 2);
    file.write_all(first)?;
    file.flush()?;
    match fault {
        "cut" => return Ok(()),
        "space" => return Err(ErrorReply::new(ErrorCode::NoSpace, "the box is full")),
        "slow" => loop {
            write.progress(0)?;
            std::thread::sleep(std::time::Duration::from_millis(5));
        },
        // Until somebody else changes the archive.
        "outrun" => {
            let original = write.original().unwrap_or_default();
            while std::fs::read_to_string(&original)?.contains("outrun") {
                write.progress(0)?;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        _ => act(&json!(fault))?,
    }
    file.write_all(second)?;
    Ok(())
}
