use std::sync::Mutex;

use serde_json::json;

use super::*;

const PLUGIN: &str = "id='notes'\nname='Notes'\nversion='1'\nprotocol=1\n[program]\nfile='x'\n\
    [settings]\n[[settings.fields]]\nkey='limit'\ntype='number'\nlabel='Limit'\n";

fn manifest(more: &str) -> Manifest {
    Manifest::parse(format!("{PLUGIN}{more}").as_bytes()).unwrap()
}

#[test]
fn a_change_reaches_the_next_request_and_names_the_plugins() {
    let settings = SavedPluginSettings::new(Arc::new(|_, _, _| Lookup::Missing));
    let fields = manifest(ANY).settings.fields;
    assert!(settings.values("notes", &fields).is_empty());
    let mut config = Config::default();
    config
        .set_plugin_value("notes", &fields, "limit", Some(&json!(4)))
        .unwrap();
    assert!(settings.values("notes", &fields).is_empty());
    assert_eq!(settings.replace(&config), ["notes".to_owned()].into());
    assert_eq!(settings.values("notes", &fields)["limit"], 4);
    assert!(settings.values("other", &fields).is_empty());
    config.general.show_hidden = !config.general.show_hidden;
    assert!(settings.replace(&config).is_empty());
    let shown = format!("{settings:?}");
    assert!(shown.contains("notes") && !shown.contains('4'), "{shown}");
}

#[test]
fn nothing_is_locked_while_a_password_is_looked_up() {
    // The lookup takes its time, and the configuration changes meanwhile.
    let inner: Arc<Mutex<Option<Arc<SavedPluginSettings>>>> = Arc::default();
    let seen = Arc::clone(&inner);
    let settings = Arc::new(SavedPluginSettings::new(Arc::new(move |_, _, _| {
        let settings = seen.lock().unwrap().clone().unwrap();
        settings.replace(&Config::default());
        Lookup::Missing
    })));
    *inner.lock().unwrap() = Some(Arc::clone(&settings));
    let error = settings
        .password("notes", "token", &CancelToken::default())
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::PasswordRequired);
    inner.lock().unwrap().take();
}

const ANY: &str = "[[provides]]\nkind='command'\nid='go'\ntitle='Go'\nfor='none'\n";

#[test]
fn what_a_plugin_provides_says_what_to_read_again() {
    assert_eq!(remembered_parts(&manifest(ANY)), RememberedParts::default());
    let places = "[[provides]]\nkind='filesystem'\nscheme='own'\nlabel='Own'\n";
    assert_eq!(
        remembered_parts(&manifest(places)),
        RememberedParts {
            places: true,
            ..RememberedParts::default()
        }
    );
    let archives = "[[provides]]\nkind='archive'\ntype='x'\nlabel='X'\nsuffixes=['.x']\n";
    assert!(remembered_parts(&manifest(&format!("{places}{archives}"))).archives);
}
