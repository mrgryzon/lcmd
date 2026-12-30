//! The sample plugin "Resize pictures" (`plugins/examples/resize-python`): its command
//! through the real plugin host, with the form filled in as the dialog does. Needs
//! Python with Pillow; without it only the message about it is tested.

#[allow(dead_code)]
mod support;

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Outcome};
use lcmd_core::plugin_command::{
    self, CommandAnswer, CommandContext, PluginCommandRun, RememberedChoices,
};
use lcmd_core::plugins::protocol::form::{Field, FormReply, Values, default_value};
use lcmd_core::plugins::{
    ChoiceQuestion, FormQuestion, GivenPassword, PasswordQuestion, PluginHost, Questions,
};
use lcmd_core::secret::Password;
use lcmd_core::vfs::VfsRegistry;
use lcmd_core::{CancelToken, Location};
use lcmd_plugin_host::PluginSettings;
use lcmd_plugin_host::protocol::ErrorReply;
use serde_json::{Value, json};
use support::{Fixture, Folder, PATIENCE, folder};

const ID: &str = "org.example.resize";
const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

/// Fills in each form with the next of `answers` over what it holds at first;
/// cancels when there is none left.
#[derive(Default)]
struct User {
    answers: Mutex<VecDeque<Value>>,
    forms: Mutex<Vec<(FormQuestion, Values)>>,
}

impl Questions for User {
    fn password(&self, _: &PasswordQuestion, _: &CancelToken) -> Option<GivenPassword> {
        None
    }

    fn choose(&self, _: &ChoiceQuestion, _: &CancelToken) -> Option<String> {
        None
    }

    fn form(&self, question: &FormQuestion, _: &CancelToken) -> Option<FormReply> {
        let fields = &question.request.form.fields;
        let mut values = question.start();
        for field in fields {
            if !values.contains_key(&field.key)
                && let Some(value) = default_value(fields, &field.key, &values)
            {
                values.insert(field.key.clone(), value);
            }
        }
        self.forms
            .lock()
            .unwrap()
            .push((question.clone(), values.clone()));
        let change = self.answers.lock().unwrap().pop_front()?;
        let change: Values = serde_json::from_value(change).unwrap();
        values.extend(change);
        Some(FormReply { values })
    }
}

struct Saved(Value);

impl PluginSettings for Saved {
    fn values(&self, _: &str, _: &[Field]) -> BTreeMap<String, Value> {
        serde_json::from_value(self.0.clone()).unwrap()
    }

    fn password(&self, _: &str, _: &str, _: &CancelToken) -> Result<Password, ErrorReply> {
        Err(ErrorReply::cancelled())
    }
}

struct Setup {
    forms: bool,
    settings: Value,
    without_pillow: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            forms: true,
            settings: json!({}),
            without_pillow: false,
        }
    }
}

struct World {
    _plugins: Fixture,
    host: Arc<PluginHost>,
    pictures: Folder,
}

impl World {
    fn new(setup: Setup) -> Option<Self> {
        let plugins = Fixture::new();
        if !plugins.python() {
            return None;
        }
        let installed = plugins.write(
            ID,
            &[
                (
                    "plugin.toml",
                    include_str!("../../../plugins/examples/resize-python/plugin.toml"),
                ),
                (
                    "resize.py",
                    include_str!("../../../plugins/examples/resize-python/resize.py"),
                ),
                (
                    "lcmd_plugin.py",
                    include_str!("../../../plugins/python/lcmd_plugin.py"),
                ),
            ],
        );
        if setup.without_pillow {
            // Stands before an installed Pillow, as if there were none.
            std::fs::create_dir(installed.join("PIL")).unwrap();
            std::fs::write(installed.join("PIL/__init__.py"), "raise ImportError\n").unwrap();
        } else if !Command::new(PYTHON)
            .args(["-c", "import PIL.Image"])
            .status()
            .is_ok_and(|status| status.success())
        {
            eprintln!("SKIPPED: Pillow is not installed, the picture sample was not tested");
            return None;
        }
        let mut options = plugins.options();
        options.forms = setup.forms;
        options.settings = Some(Arc::new(Saved(setup.settings)));
        Some(Self {
            _plugins: plugins,
            host: Arc::new(PluginHost::new(options)),
            pictures: folder(),
        })
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.pictures.path.join(name)
    }

    /// Runs Python in the folder of the pictures; what it printed.
    fn python(&self, script: &str) -> String {
        let output = Command::new(PYTHON)
            .args(["-c", &format!("from PIL import Image\n{script}")])
            .current_dir(&self.pictures.path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn size(&self, name: &str) -> String {
        self.python(&format!("print(*Image.open({name:?}).size)"))
    }

    /// Runs the command on `items`, filling in the forms with `answers`.
    fn run(&self, items: &[&str], answers: &[Value]) -> (Outcome, CommandAnswer, Arc<User>) {
        let user = Arc::new(User {
            answers: Mutex::new(answers.iter().cloned().collect()),
            ..User::default()
        });
        let command = plugin_command::commands(&self.host, |_| true)
            .into_iter()
            .next()
            .expect("the command");
        let registry = VfsRegistry::default();
        let context = CommandContext {
            folder: Location::local(&self.pictures.path),
            items: items
                .iter()
                .map(|name| {
                    let location = Location::local(self.path(name));
                    Arc::new(registry.resolve(&location).stat(&location).unwrap())
                })
                .collect(),
            other_folder: Location::local(&self.pictures.path),
        };
        let run = PluginCommandRun::new(
            Arc::clone(&self.host),
            command,
            context,
            Arc::clone(&user) as _,
            RememberedChoices::default(),
        );
        let answer = run.answer();
        let manager = JobManager::new(1);
        let events: mpsc::Receiver<JobEvent> = manager.subscribe();
        manager.submit(run);
        let outcome = loop {
            if let JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } = events.recv_timeout(PATIENCE).expect("the job ends")
            {
                break outcome;
            }
        };
        let answer = answer.lock().unwrap().take().unwrap_or_default();
        (outcome, answer, user)
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.host.shutdown();
    }
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

/// A wide PNG and a JPEG that its camera says is turned.
const PICTURES: &str = "Image.new('RGBA', (2000, 1000), (9, 9, 9, 100)).save('a.png')\n\
    data = Image.Exif(); data[274] = 6; data[271] = 'Camera'\n\
    Image.new('RGB', (800, 400)).save('turned.jpg', exif=data)";
/// The camera of a picture, or nothing.
const CAMERA: &str = "data = Image.open('small/turned.jpg').getexif()\n\
    print(data.get(271, ''), data.get(274, ''))";

#[test]
fn pictures_are_made_smaller_into_a_folder_of_their_own() {
    let Some(world) = World::new(Setup::default()) else {
        return;
    };
    world.python(PICTURES);
    let before = (read(&world.path("a.png")), read(&world.path("turned.jpg")));
    let (outcome, answer, user) = world.run(&["a.png", "turned.jpg"], &[json!({})]);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        answer.message.as_deref(),
        Some("Pictures resized: 2, left out: 0")
    );
    assert_eq!(answer.text, None);
    assert_eq!(world.size("small/a.png"), "1600 800");
    // Turned as the camera said, never enlarged, and without the camera's data.
    assert_eq!(world.size("small/turned.jpg"), "400 800");
    assert_eq!(world.python(CAMERA), "");
    assert_eq!(
        before,
        (read(&world.path("a.png")), read(&world.path("turned.jpg")))
    );
    let forms = user.forms.lock().unwrap();
    let start = &forms[0].1;
    assert_eq!(start["target"], json!(world.path("small")));
    assert_eq!(start["quality"], json!(85));
    assert_eq!(start["replace"], json!(false));
    let folders = [world.path("small"), world.pictures.path.clone()];
    assert_eq!(answer.refresh, folders.map(Location::local));
}

#[test]
fn the_settings_page_is_used_and_formats_change() {
    let settings = json!({"quality": 40, "keep_data": true});
    let Some(world) = World::new(Setup {
        settings,
        ..Setup::default()
    }) else {
        return;
    };
    world.python(PICTURES);
    let (outcome, _, user) = world.run(&["turned.jpg"], &[json!({})]);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(user.forms.lock().unwrap()[0].1["quality"], json!(40));
    assert_eq!(world.python(CAMERA), "Camera");
    // Transparent parts of a PNG are white in a JPEG.
    let (outcome, _, _) = world.run(&["a.png"], &[json!({"format": "JPEG", "edge": 100})]);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(world.size("small/a.jpg"), "100 50");
    let pixel = world.python("print(Image.open('small/a.jpg').getpixel((5, 5))[0] > 150)");
    assert_eq!(pixel, "True");
}

#[test]
fn a_file_is_replaced_only_when_the_form_says_so() {
    let Some(world) = World::new(Setup::default()) else {
        return;
    };
    world.python(PICTURES);
    std::fs::create_dir(world.path("small")).unwrap();
    std::fs::write(world.path("small/a.png"), "mine").unwrap();
    let outside = folder();
    let kept = outside.path.join("kept");
    std::fs::write(&kept, "kept").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&kept, world.path("small/turned.jpg")).unwrap();

    let items = ["a.png", "turned.jpg"];
    let (outcome, answer, _) = world.run(&items, &[json!({})]);
    assert_eq!(outcome, Outcome::Ok);
    let said = answer.text.unwrap();
    assert!(
        said.contains("a.png: a file with this name exists"),
        "{said}"
    );
    assert_eq!(read(&world.path("small/a.png")), b"mine");
    assert_eq!(read(&kept), b"kept");

    let (outcome, answer, _) = world.run(&items, &[json!({"replace": true})]);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(answer.text, None);
    assert_eq!(world.size("small/a.png"), "1600 800");
    // A link is replaced itself, never what it leads to.
    assert_eq!(read(&kept), b"kept");
    assert!(!world.path("small/turned.jpg").is_symlink());
    // Nothing else is left behind.
    assert_eq!(std::fs::read_dir(world.path("small")).unwrap().count(), 2);
}

#[test]
fn a_picture_of_the_same_command_is_never_replaced() {
    let Some(world) = World::new(Setup::default()) else {
        return;
    };
    world.python(
        "Image.new('RGB', (40, 40)).save('a.png'); Image.new('RGB', (30, 30)).save('a.jpg')",
    );
    let jpeg = read(&world.path("a.jpg"));
    let answers = json!({
        "format": "JPEG", "edge": 16, "replace": true, "target": world.pictures.path,
    });
    let (outcome, answer, _) = world.run(&["a.png", "a.jpg"], &[answers]);
    assert_eq!(outcome, Outcome::Ok);
    let said = answer.text.unwrap();
    assert!(
        said.contains("a.png: it would replace another of these pictures"),
        "{said}"
    );
    // a.jpg was asked to be replaced by its own smaller copy.
    assert_ne!(read(&world.path("a.jpg")), jpeg);
    assert_eq!(world.size("a.jpg"), "16 16");
}

#[test]
fn hostile_and_broken_pictures_are_left_out() {
    let Some(world) = World::new(Setup::default()) else {
        return;
    };
    world.python(
        "Image.new('1', (10000, 10000)).save('many.png')\n\
         import struct, zlib\n\
         data = bytearray(open('many.png', 'rb').read())\n\
         data[16:24] = struct.pack('>II', 30000, 30000)\n\
         data[29:33] = struct.pack('>I', zlib.crc32(data[12:29]))\n\
         open('huge.png', 'wb').write(data)\n\
         open('broken.png', 'wb').write(b'no picture')\n\
         open('script.png', 'wb').write(b'%!PS-Adobe-3.0 EPSF-3.0\\n%%BoundingBox: 0 0 9 9\\n')\n\
         frames = [Image.new('L', (20, 20), n) for n in (0, 200)]\n\
         frames[0].save('moving.gif', save_all=True, append_images=frames[1:])\n\
         Image.new('RGB', (20, 20)).save('good.png')",
    );
    let items = [
        "many.png",
        "huge.png",
        "broken.png",
        "script.png",
        "moving.gif",
        "good.png",
    ];
    let (outcome, answer, _) = world.run(&items, &[json!({"edge": 16})]);
    assert_eq!(outcome, Outcome::Ok);
    let said = answer.text.unwrap();
    for name in ["many.png: it has too many", "huge.png: it has too many"] {
        assert!(said.contains(name), "{said}");
    }
    for name in [
        "broken.png: it cannot",
        "script.png: it cannot",
        "moving.gif: it is animated",
    ] {
        assert!(said.contains(name), "{said}");
    }
    assert_eq!(world.size("small/good.png"), "16 16");
    assert_eq!(std::fs::read_dir(world.path("small")).unwrap().count(), 1);
}

#[test]
fn a_folder_that_cannot_be_used_is_shown_in_the_form() {
    let Some(world) = World::new(Setup::default()) else {
        return;
    };
    world.python("Image.new('RGB', (40, 40)).save('a.png')");
    let wrong = json!({"target": world.path("a.png"), "edge": 20});
    let (outcome, _, user) = world.run(&["a.png"], &[json!({"target": "relative"}), wrong]);
    // The third form is cancelled: nothing is made.
    assert_eq!(outcome, Outcome::Cancelled);
    let forms = user.forms.lock().unwrap();
    assert_eq!(forms.len(), 3);
    assert!(forms[1].0.request.errors["target"].contains("whole path"));
    assert!(forms[2].0.request.errors["target"].contains("cannot be written"));
    // What the user entered is still there.
    assert_eq!(forms[2].1["edge"], json!(20));
    assert!(!world.path("small").exists());
}

#[test]
fn an_lcmd_without_forms_and_a_missing_pillow_are_said() {
    for (setup, words) in [
        (
            Setup {
                forms: false,
                ..Setup::default()
            },
            "needs lcmd 1.0.0-beta.3",
        ),
        (
            Setup {
                without_pillow: true,
                ..Setup::default()
            },
            "python3-pil",
        ),
    ] {
        let Some(world) = World::new(setup) else {
            continue;
        };
        std::fs::write(world.path("a.png"), "x").unwrap();
        let (outcome, _, user) = world.run(&["a.png"], &[json!({})]);
        let said = format!("{outcome:?}");
        assert!(matches!(outcome, Outcome::Failed(_)), "{said}");
        assert!(said.contains(words), "{said}");
        assert!(user.forms.lock().unwrap().is_empty());
        assert!(!world.path("small").exists());
    }
}

/// A picture of every format that is read, with a marker in each place that the
/// format has for data about it: `SECRET` in all of them.
const MARKED: &str = r#"
import struct
from PIL import PngImagePlugin, TiffImagePlugin

def entry(tag, kind, count, value):
    return struct.pack('<HHII', tag, kind, count, value)

# EXIF with a description, a place (GPS), XMP and a thumbnail of its own.
parts = [b'SECRET-exif\0', b'SECRET-gps\0', b'SECRET-thumbnail', b'SECRET-xmp']
first = 8 + 2 + 4 * 12 + 4
xmp_at = first + len(parts[0])
gps = xmp_at + len(parts[3])
second = gps + 2 + 12 + 4 + len(parts[1])
thumbnail = second + 2 + 2 * 12 + 4
exif = b'Exif\0\0II*\0' + struct.pack('<I', 8)
exif += struct.pack('<H', 4) + entry(270, 2, len(parts[0]), first)
exif += entry(271, 2, 4, int.from_bytes(b'Cam\0', 'little'))
exif += entry(700, 1, len(parts[3]), xmp_at)
exif += entry(34853, 4, 1, gps) + struct.pack('<I', second) + parts[0] + parts[3]
exif += struct.pack('<H', 1) + entry(27, 7, len(parts[1]), gps + 2 + 12 + 4)
exif += struct.pack('<I', 0) + parts[1]
exif += struct.pack('<H', 2) + entry(513, 4, 1, thumbnail)
exif += entry(514, 4, 1, len(parts[2])) + struct.pack('<I', 0) + parts[2]

picture = Image.new('RGB', (40, 40), 'red')
xmp = b'<x:xmpmeta xmlns:x="adobe:ns:meta/">SECRET-xmp</x:xmpmeta>'
picture.save('jpg.jpg', exif=exif, xmp=xmp, comment=b'SECRET-comment')
text = PngImagePlugin.PngInfo()
text.add_text('Comment', 'SECRET-text')
text.add_text('Description', 'SECRET-packed', zip=True)
text.add_itxt('XML:com.adobe.xmp', xmp.decode())
picture.save('png.png', exif=exif, pnginfo=text)
picture.save('webp.webp', exif=exif, xmp=xmp)
picture.save('gif.gif', comment=b'SECRET-comment')
picture.save('bmp.bmp')
tags = TiffImagePlugin.ImageFileDirectory_v2()
tags[270] = 'SECRET-description'
tags[315] = 'SECRET-artist'
tags[700] = xmp
picture.save('tif.tif', tiffinfo=tags)
"#;
const INPUTS: [&str; 6] = [
    "jpg.jpg",
    "png.png",
    "webp.webp",
    "gif.gif",
    "bmp.bmp",
    "tif.tif",
];

/// Every marker that is left in the files of `small`, as `file: where`.
const LEFT: &str = r"
import os
for name in sorted(os.listdir('small')):
    path = os.path.join('small', name)
    with Image.open(path) as image:
        image.load()
        found = {'bytes': open(path, 'rb').read(), 'info': image.info,
                 'exif': dict(image.getexif()), 'gps': image.getexif().get_ifd(34853)}
    for place, value in found.items():
        if 'SECRET' in repr(value):
            print(name, place)
";

/// Resizes [`INPUTS`] to each choice of "Format" in turn, and tells `check` what
/// was written to `small`.
fn every_format(keep_data: bool, check: impl Fn(&World, &str)) {
    let Some(world) = World::new(Setup {
        settings: json!({ "keep_data": keep_data }),
        ..Setup::default()
    }) else {
        return;
    };
    world.python(MARKED);
    for format in ["same", "JPEG", "PNG", "WEBP"] {
        let answers = json!({"format": format, "edge": 20});
        let (outcome, answer, _) = world.run(&INPUTS, &[answers]);
        assert_eq!(outcome, Outcome::Ok, "{format}");
        assert_eq!(answer.text, None, "{format}");
        assert_eq!(std::fs::read_dir(world.path("small")).unwrap().count(), 6);
        check(&world, format);
        std::fs::remove_dir_all(world.path("small")).unwrap();
    }
}

#[test]
fn resize_leaves_out_all_data_about_a_picture() {
    every_format(false, |world, format| {
        assert_eq!(world.python(LEFT), "", "to {format}");
    });
}

#[test]
fn resize_keeps_exif_and_nothing_else_when_the_setting_says_so() {
    every_format(true, |world, format| {
        let left = world.python(LEFT);
        for part in ["xmp", "comment", "text", "packed", "artist", "description"] {
            let script = format!(
                "import os\n\
                 print(any(b'SECRET-{part}' in open('small/' + n, 'rb').read() \
                 or 'SECRET-{part}' in repr(Image.open('small/' + n).info) \
                 for n in os.listdir('small')))"
            );
            assert_eq!(world.python(&script), "False", "{part} to {format}: {left}");
        }
        // EXIF, with the place, in every JPEG, PNG and WebP copy of one that had it.
        let names: &[&str] = match format {
            "same" => &["jpg.jpg", "png.png", "webp.webp"],
            "JPEG" => &["jpg.jpg", "png.jpg", "webp.jpg"],
            "PNG" => &["jpg.png", "png.png", "webp.png"],
            _ => &["jpg.webp", "png.webp", "webp.webp"],
        };
        for name in names {
            let data = world.python(&format!(
                "data = Image.open('small/{name}').getexif()\n\
                 print(data.get(270), data.get(271), data.get_ifd(34853).get(27))"
            ));
            assert_eq!(data, "SECRET-exif Cam b'SECRET-gps\\x00'", "{name}");
        }
    });
}
