//! A content plugin: loading it and calling it.

use std::ffi::c_int;
use std::marker::PhantomData;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use super::abi::{Ansi, SetDefaultParams, Wide};
use super::library::{self, Characters, Either, default_params, either, function};
use super::system::from_ansi;
use super::wdx_abi::{
    self as abi, GetDetectString, GetSupportedField, GetSupportedFieldFlags, GetValue,
    PluginUnloading, StopGetValue,
};
use crate::text::{Text, until_nul};

/// The types of fields: the numbers of [`Field::kind`].
pub mod kind {
    pub use super::abi::{
        FT_BOOLEAN, FT_DATE, FT_DATE_TIME, FT_MULTIPLE_CHOICE, FT_NUMERIC_32, FT_NUMERIC_64,
        FT_NUMERIC_FLOATING, FT_STRING, FT_STRING_WIDE, FT_TIME,
    };
}

/// Version 2.12 of the interface.
const INTERFACE: u32 = 12;
/// The room a plugin is told for a name, a list of units and the detect string: Total
/// Commander has 2 KiB for the last one.
const TEXT_ROOM: usize = 4096;
/// And for a value, in bytes.
const VALUE_ROOM: usize = 8192;
/// What the buffers have after that, for plugins that do not look: some write a character
/// too many.
const SPARE: usize = 8192;

/// A field as the plugin tells about it. Nothing is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: Text,
    /// The names of the units, or the choices, with `|` between them.
    pub units: Text,
    pub kind: i32,
    /// Only for the search dialog of Total Commander, with a parameter.
    pub search_only: bool,
}

/// A value as the plugin has written it. No number is checked.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Integer(i64),
    /// With the text to show instead, when there is one.
    Float(f64, Option<Text>),
    /// Year, month and day of a local time.
    Date([i32; 3]),
    /// Hour, minute and second.
    Time([i32; 3]),
    /// A `FILETIME`: steps of 100 ns since 1601, UTC.
    DateTime(u64),
    Bool(bool),
    Text(Text),
}

/// A loaded content plugin. As a packer plugin, it stays on the thread it was made on.
pub struct Wdx {
    field: GetSupportedField,
    value: Either<GetValue<Ansi>, GetValue<Wide>>,
    detect: Option<GetDetectString>,
    flags: Option<GetSupportedFieldFlags>,
    unloading: Option<PluginUnloading>,
    stopper: Arc<Stopper>,
    _one_thread: PhantomData<*const ()>,
}

/// Tells the plugin, from another thread, not to go on with the value it is getting.
pub struct Stopper {
    stop: Option<Either<StopGetValue<Ansi>, StopGetValue<Wide>>>,
    /// The file of the call that runs now.
    path: Mutex<Option<Characters>>,
}

impl Stopper {
    pub fn stop(&self) {
        let Some(stop) = &self.stop else { return };
        // The call cannot end before the plugin has returned from this one.
        let mut path = self.path.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(path) = &mut *path else { return };
        // SAFETY: the path ends with a NUL and is kept by the lock. The interface asks for
        // this call from another thread while a value is being got.
        unsafe {
            match stop {
                Either::Ansi(stop) => stop(path.as_ansi()),
                Either::Wide(stop) => stop(path.as_wide()),
            }
        }
    }

    fn set(&self, path: Option<Characters>) {
        *self.path.lock().unwrap_or_else(PoisonError::into_inner) = path;
    }
}

/// Where a plugin writes a value: zeros before the call, and aligned for every type.
#[repr(C, align(16))]
struct Buffer([u8; VALUE_ROOM + SPARE]);

impl Wdx {
    /// Loads the plugin at the absolute path `path`, which runs its code. It keeps its
    /// settings in the file `ini`.
    pub fn load(path: &Path, ini: &str) -> Result<Self, String> {
        let library = library::load(path)?;
        let missing = |name: &str| format!("it has no function {name}, so it is no content plugin");
        // SAFETY: in this block each name goes with the type the documentation gives
        // it (`wdx_abi`).
        let (plugin, set_params) = unsafe {
            let plugin = Self {
                field: function(library, "ContentGetSupportedField", 4)
                    .ok_or(missing("ContentGetSupportedField"))?,
                value: either!(library, "ContentGetValue", 6).ok_or(missing("ContentGetValue"))?,
                detect: function(library, "ContentGetDetectString", 2),
                flags: function(library, "ContentGetSupportedFieldFlags", 1),
                unloading: function(library, "ContentPluginUnloading", 0),
                stopper: Arc::new(Stopper {
                    stop: either!(library, "ContentStopGetValue", 1),
                    path: Mutex::new(None),
                }),
                _one_thread: PhantomData,
            };
            let set_params: Option<SetDefaultParams> =
                function(library, "ContentSetDefaultParams", 1);
            (plugin, set_params)
        };
        if let Some(set_params) = set_params
            && let Some(mut params) = default_params(ini, INTERFACE)
        {
            // SAFETY: the structure is valid during the call, and says its size.
            unsafe { set_params(&raw mut params) };
        }
        Ok(plugin)
    }

    pub fn stopper(&self) -> Arc<Stopper> {
        Arc::clone(&self.stopper)
    }

    /// The fields, at most `limit`.
    pub fn fields(&self, limit: usize) -> Vec<Field> {
        // SAFETY: a function that gets a number.
        let flags = |index| self.flags.map_or(0, |flags| unsafe { flags(index) });
        let has_flags = flags(-1) != 0;
        let mut fields = Vec::new();
        let limit = c_int::try_from(limit).unwrap_or(c_int::MAX);
        for index in 0..limit {
            let mut name = vec![0u8; TEXT_ROOM + SPARE];
            let mut units = name.clone();
            // SAFETY: both buffers have more room than the plugin is told, and are zeroed.
            let kind = unsafe {
                (self.field)(
                    index,
                    name.as_mut_ptr().cast(),
                    units.as_mut_ptr().cast(),
                    room(TEXT_ROOM),
                )
            };
            if kind == abi::FT_NO_MORE_FIELDS {
                break;
            }
            fields.push(Field {
                name: from_ansi(until_nul(&name[..TEXT_ROOM])),
                units: from_ansi(until_nul(&units[..TEXT_ROOM])),
                kind,
                search_only: has_flags && flags(index) & abi::CONTFLAGS_SEARCH_PAGE_ONLY != 0,
            });
        }
        fields
    }

    /// What says which files the plugin is for; `None` when it says nothing.
    pub fn detect_string(&self) -> Option<Text> {
        let detect = self.detect?;
        let mut text = vec![0u8; TEXT_ROOM + SPARE];
        // SAFETY: as in `fields`.
        unsafe { detect(text.as_mut_ptr().cast(), room(TEXT_ROOM)) };
        Some(from_ansi(until_nul(&text[..TEXT_ROOM])))
    }

    /// The value of a field of the file at `path`; `None` when there is none, or the
    /// plugin cannot read the file. An error: the plugin cannot be told the path.
    pub fn value(&self, path: &str, field: i32, unit: i32) -> Result<Option<Value>, BadPath> {
        if let Some(stop) = &self.stopper.stop {
            // The two functions can differ in their characters.
            self.stopper.set(Characters::like(stop, path));
        }
        let mut path = Characters::like(&self.value, path).ok_or(BadPath)?;
        let mut buffer = Box::new(Buffer([0; VALUE_ROOM + SPARE]));
        let value = buffer.0.as_mut_ptr().cast();
        // SAFETY: the path ends with a NUL. The buffer is zeroed, aligned for every type
        // and longer than the plugin is told. Both live until the call is over. Without
        // the flag for slow fields the plugin has to return the value now.
        let result = unsafe {
            match self.value {
                Either::Ansi(get) => get(path.as_ansi(), field, unit, value, room(VALUE_ROOM), 0),
                Either::Wide(get) => get(path.as_wide(), field, unit, value, room(VALUE_ROOM), 0),
            }
        };
        self.stopper.set(None);
        let is_wide = matches!(self.value, Either::Wide(_));
        Ok(read(result, &buffer.0[..VALUE_ROOM], is_wide))
    }

    /// The last call.
    pub fn unload(&self) {
        if let Some(unloading) = self.unloading {
            // SAFETY: a function without parameters.
            unsafe { unloading() };
        }
    }
}

/// The plugin cannot be told the path of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadPath;

fn room(bytes: usize) -> c_int {
    c_int::try_from(bytes).unwrap_or(0)
}

/// What is in the buffer after `ContentGetValue` has returned `result`: a type, which need
/// not be that of the field, or why there is no value. `is_wide`: it was the function for
/// wide characters.
fn read(result: c_int, buffer: &[u8], is_wide: bool) -> Option<Value> {
    fn numbers<const N: usize>(buffer: &[u8]) -> Option<[u8; N]> {
        buffer.get(..N)?.try_into().ok()
    }
    let fields = || {
        let bytes: [u8; 6] = numbers(buffer)?;
        let field = |at: usize| i32::from(u16::from_ne_bytes([bytes[at], bytes[at + 1]]));
        Some([field(0), field(2), field(4)])
    };
    let ansi = |bytes| from_ansi(until_nul(bytes));
    let wide = |bytes: &[u8]| {
        let (units, _) = bytes.as_chunks();
        let units: Vec<u16> = units.iter().copied().map(u16::from_ne_bytes).collect();
        Text::Unicode(String::from_utf16_lossy(until_nul(&units)))
    };
    Some(match result {
        abi::FT_NUMERIC_32 => Value::Integer(i32::from_ne_bytes(numbers(buffer)?).into()),
        abi::FT_NUMERIC_64 => Value::Integer(i64::from_ne_bytes(numbers(buffer)?)),
        abi::FT_NUMERIC_FLOATING => {
            let after = buffer.get(8..)?;
            let text = if is_wide { wide(after) } else { ansi(after) };
            let number = f64::from_ne_bytes(numbers(buffer)?);
            Value::Float(number, Some(text).filter(|text| text.len() > 0))
        }
        abi::FT_DATE => Value::Date(fields()?),
        abi::FT_TIME => Value::Time(fields()?),
        abi::FT_BOOLEAN => Value::Bool(numbers::<4>(buffer)? != [0; 4]),
        abi::FT_MULTIPLE_CHOICE | abi::FT_STRING => Value::Text(ansi(buffer)),
        abi::FT_STRING_WIDE => Value::Text(wide(buffer)),
        abi::FT_DATE_TIME => {
            // Two halves of 32 bits, the low one first.
            let bytes: [u8; 8] = numbers(buffer)?;
            let half = |at: usize| {
                let half = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
                u64::from(u32::from_ne_bytes(half))
            };
            Value::DateTime(half(4) << 32 | half(0))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(bytes: &[u8]) -> Vec<u8> {
        let mut buffer = vec![0; 64];
        buffer[..bytes.len()].copy_from_slice(bytes);
        buffer
    }

    #[test]
    fn values_are_read_by_the_type_that_was_returned() {
        let text = |text: &str| Text::Unicode(text.to_owned());
        let wide =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_ne_bytes).collect() };
        let read = |kind, bytes: &[u8]| read(kind, &buffer(bytes), true);
        assert_eq!(
            read(kind::FT_NUMERIC_32, &(-5i32).to_ne_bytes()),
            Some(Value::Integer(-5))
        );
        assert_eq!(
            read(kind::FT_NUMERIC_64, &i64::MIN.to_ne_bytes()),
            Some(Value::Integer(i64::MIN))
        );
        assert_eq!(read(kind::FT_BOOLEAN, &[0, 0, 1]), Some(Value::Bool(true)));
        assert_eq!(read(kind::FT_BOOLEAN, &[]), Some(Value::Bool(false)));
        let date: Vec<u8> = [2026u16, 12, 24]
            .into_iter()
            .flat_map(u16::to_ne_bytes)
            .collect();
        assert_eq!(
            read(kind::FT_DATE, &date),
            Some(Value::Date([2026, 12, 24]))
        );
        assert_eq!(
            read(kind::FT_TIME, &date),
            Some(Value::Time([2026, 12, 24]))
        );
        assert_eq!(
            read(kind::FT_STRING, b"abc"),
            Some(Value::Text(text("abc")))
        );
        assert_eq!(
            read(kind::FT_STRING_WIDE, &wide("żółw")),
            Some(Value::Text(text("żółw")))
        );
        let time: Vec<u8> = [2u32, 1].into_iter().flat_map(u32::to_ne_bytes).collect();
        assert_eq!(
            read(kind::FT_DATE_TIME, &time),
            Some(Value::DateTime((1 << 32) + 2))
        );
        // Errors, "later", types without a value to show, nonsense.
        for result in [
            0,
            -1,
            -2,
            -3,
            -4,
            -5,
            -6,
            9,
            12,
            13,
            100,
            i32::MIN,
            i32::MAX,
        ] {
            assert_eq!(read(result, &[1; 8]), None);
        }
    }

    #[test]
    fn a_number_has_its_text_in_the_characters_of_the_function() {
        let mut bytes = 1.5f64.to_ne_bytes().to_vec();
        let found = |bytes: &[u8], is_wide| match read(3, &buffer(bytes), is_wide) {
            Some(Value::Float(number, text)) if number.to_bits() == 1.5f64.to_bits() => text,
            other => panic!("{other:?}"),
        };
        assert_eq!(found(&bytes, true), None);
        bytes.extend(b"1\x002\0");
        assert_eq!(found(&bytes, false), Some(Text::Unicode("1".into())));
        assert_eq!(found(&bytes, true), Some(Text::Unicode("12".into())));
    }

    #[test]
    fn text_without_an_end_stops_at_the_end_of_the_buffer() {
        for kind in 1..=12 {
            for length in 0..20 {
                let _ = read(kind, &vec![b'x'; length], length % 3 == 0);
            }
        }
        assert_eq!(
            read(8, b"abc", false),
            Some(Value::Text(Text::Unicode("abc".into())))
        );
    }
}
