//! The fields of a cloud storage location (S3 and compatible, Azure Blob
//! Storage), shared by the Connect to server dialog and the Network locations
//! edit form: the bucket or container (optional: without one the location is
//! the whole account, whose buckets or containers are its folders), an
//! optional folder, the endpoint, the region, path-style addressing, the
//! access key id and the credential mode.
//! The secret row is shown by the owner (it decides when one is needed). The
//! secret is never written into a location: it goes to the credential store or
//! straight to the backend.

use std::cell::Cell;

use gtk::prelude::*;
use lcmd_core::n_;
use lcmd_core::network::{
    CloudProvider, CloudUri, CredentialMode, LocationProblem, NetworkLocation, UriProblem,
};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::gettext;

/// The credential choices of the edit form (saved locations).
pub const SAVED_MODES: [(CredentialMode, &str); 4] = [
    (CredentialMode::Ask, n_!("Ask every time")),
    (CredentialMode::Stored, n_!("Remember secret")),
    (CredentialMode::Anonymous, n_!("Anonymous (public data)")),
    (CredentialMode::Environment, n_!("Use environment")),
];

/// The credential choices of the Connect to server dialog (the secret is typed
/// there; "Remember password" decides whether it is saved).
pub const CONNECT_MODES: [(CredentialMode, &str); 3] = [
    (CredentialMode::Ask, n_!("Access key")),
    (CredentialMode::Anonymous, n_!("Anonymous (public data)")),
    (CredentialMode::Environment, n_!("Use environment")),
];

/// The technical details of a failed connection test: a collapsed "Details"
/// expander with selectable text, below the sentence in `summary`. It hides
/// itself whenever the sentence changes, so show the details after setting it.
pub struct FailureDetails {
    expander: gtk::Expander,
    text: gtk::Label,
}

impl FailureDetails {
    pub fn new(summary: &gtk::Label) -> Self {
        let text = gtk::Label::new(None);
        text.set_wrap(true);
        text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        text.set_xalign(0.0);
        text.set_hexpand(true);
        // A long line wraps instead of widening the dialog.
        text.set_max_width_chars(56);
        text.set_selectable(true);
        text.add_css_class("monospace");
        text.add_css_class("caption");
        text.update_property(&[gtk::accessible::Property::Label(&gettext("Error details"))]);
        let expander = gtk::Expander::new(Some(&gettext("Details")));
        expander.set_hexpand(true);
        expander.set_child(Some(&text));
        expander.set_visible(false);
        let details = Self { expander, text };
        let expander = details.expander.clone();
        summary.connect_label_notify(move |_| {
            expander.set_visible(false);
            expander.set_expanded(false);
        });
        details
    }

    pub fn widget(&self) -> &gtk::Expander {
        &self.expander
    }

    /// Shows `detail` (hides the expander when there is none).
    pub fn set(&self, detail: Option<&str>) {
        self.text.set_text(detail.unwrap_or_default());
        self.expander
            .set_visible(detail.is_some_and(|d| !d.is_empty()));
    }
}

pub struct CloudFields {
    provider: Cell<CloudProvider>,
    modes: &'static [(CredentialMode, &'static str)],
    pub account: adw::EntryRow,
    pub container: adw::EntryRow,
    pub folder: adw::EntryRow,
    pub endpoint: adw::EntryRow,
    pub region: adw::EntryRow,
    pub path_style: adw::SwitchRow,
    pub key_id: adw::EntryRow,
    pub mode: adw::ComboRow,
    pub secret: adw::PasswordEntryRow,
}

impl CloudFields {
    pub fn new(modes: &'static [(CredentialMode, &'static str)]) -> Self {
        let entry = |title: String| adw::EntryRow::builder().title(title).build();
        let labels: Vec<String> = modes.iter().map(|(_, label)| gettext(label)).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let fields = Self {
            provider: Cell::new(CloudProvider::S3),
            modes,
            account: entry(gettext("Storage account")),
            container: entry(gettext("Bucket (optional)")),
            folder: entry(gettext("Folder (optional)")),
            endpoint: entry(gettext("Endpoint (optional)")),
            region: entry(gettext("Region (optional)")),
            path_style: adw::SwitchRow::builder()
                .title(gettext("Path-style addressing"))
                .subtitle(gettext(
                    "Needed by most S3-compatible servers, such as MinIO",
                ))
                .build(),
            key_id: entry(gettext("Access key ID")),
            mode: adw::ComboRow::builder()
                .title(gettext("Credentials"))
                .model(&gtk::StringList::new(&labels))
                .build(),
            secret: adw::PasswordEntryRow::builder()
                .title(gettext("Secret access key"))
                .build(),
        };
        fields
            .endpoint
            .set_tooltip_text(Some(&gettext("For example https://minio.example.com:9000")));
        fields.region.set_tooltip_text(Some(&gettext(
            "For example eu-central-1; empty for us-east-1",
        )));
        for row in fields.entries() {
            row.connect_changed(|row| row.remove_css_class("error"));
        }
        fields.set_provider(CloudProvider::S3);
        fields
    }

    /// The storage rows, in order (for a group or a boxed list).
    pub fn storage_rows(&self) -> [gtk::Widget; 6] {
        [
            self.account.clone().upcast(),
            self.container.clone().upcast(),
            self.folder.clone().upcast(),
            self.endpoint.clone().upcast(),
            self.region.clone().upcast(),
            self.path_style.clone().upcast(),
        ]
    }

    /// The text rows (Enter in any of them submits the form).
    pub fn entries(&self) -> [&adw::EntryRow; 6] {
        [
            &self.account,
            &self.container,
            &self.folder,
            &self.endpoint,
            &self.region,
            &self.key_id,
        ]
    }

    /// The subtitle of the "Advanced" expander: what its rows are for, per provider.
    pub fn advanced_subtitle(provider: CloudProvider) -> String {
        match provider {
            CloudProvider::S3 => gettext("For S3-compatible servers, other regions and emulators"),
            CloudProvider::Azure | CloudProvider::AzureDfs | CloudProvider::AzureFiles => {
                gettext("For other endpoints, such as an Azure emulator")
            }
        }
    }

    pub fn provider(&self) -> CloudProvider {
        self.provider.get()
    }

    /// Shows the rows `provider` uses and names them for it.
    pub fn set_provider(&self, provider: CloudProvider) {
        self.provider.set(provider);
        let s3 = provider == CloudProvider::S3;
        self.account.set_visible(!s3);
        self.region.set_visible(s3);
        self.path_style.set_visible(s3);
        self.container.set_title(&match provider {
            CloudProvider::S3 => gettext("Bucket (optional)"),
            CloudProvider::Azure => gettext("Container (optional)"),
            CloudProvider::AzureDfs => gettext("File system (optional)"),
            CloudProvider::AzureFiles => gettext("Share (optional)"),
        });
        self.container.set_tooltip_text(Some(&match provider {
            CloudProvider::S3 => {
                gettext("Leave empty to see all buckets of the account and create or delete them")
            }
            CloudProvider::Azure => gettext(
                "Leave empty to see all containers of the account and create or delete them",
            ),
            CloudProvider::AzureDfs => gettext(
                "Leave empty to see all file systems of the account and create or delete them",
            ),
            CloudProvider::AzureFiles => {
                gettext("Leave empty to see all shares of the account and create or delete them")
            }
        }));
        self.secret.set_title(&if s3 {
            gettext("Secret access key")
        } else {
            gettext("Account key or SAS token")
        });
        self.update_key_id();
    }

    pub fn selected_mode(&self) -> CredentialMode {
        self.modes
            .get(self.mode.selected() as usize)
            .map_or(CredentialMode::Ask, |(mode, _)| *mode)
    }

    /// Selects `mode` (or the first choice when the form does not offer it).
    pub fn set_mode(&self, mode: CredentialMode) {
        let index = self
            .modes
            .iter()
            .position(|(candidate, _)| *candidate == mode)
            .unwrap_or_default();
        self.mode
            .set_selected(u32::try_from(index).unwrap_or_default());
        self.update_key_id();
    }

    /// Whether the selected mode signs requests with keys (S3 needs the key id).
    pub fn uses_keys(&self) -> bool {
        matches!(
            self.selected_mode(),
            CredentialMode::Ask | CredentialMode::Stored
        )
    }

    /// The key id row is there for S3 when keys are used (Azure keys belong to
    /// the account of the address).
    pub fn update_key_id(&self) {
        self.key_id
            .set_visible(self.provider() == CloudProvider::S3 && self.uses_keys());
    }

    /// Fills the rows from a saved location.
    pub fn fill(&self, location: &NetworkLocation) {
        if let Some(uri) = location.cloud() {
            self.set_provider(uri.provider);
            self.fill_uri(&uri);
        }
        self.endpoint
            .set_text(location.endpoint.as_deref().unwrap_or_default());
        self.region
            .set_text(location.region.as_deref().unwrap_or_default());
        self.path_style.set_active(location.path_style);
        self.key_id
            .set_text(location.username.as_deref().unwrap_or_default());
        self.set_mode(location.credential);
    }

    /// Fills the address rows from a URI.
    pub fn fill_uri(&self, uri: &CloudUri) {
        self.set_provider(uri.provider);
        self.account.set_text(&uri.account);
        self.container.set_text(&uri.container);
        self.folder.set_text(&uri.key);
    }

    /// The entered address (`Err` with the sentence and the row to mark).
    pub fn entered_uri(&self) -> Result<CloudUri, (String, Option<adw::EntryRow>)> {
        let provider = self.provider();
        let base = CloudUri {
            provider,
            account: if provider.has_account() {
                self.account.text().trim().to_owned()
            } else {
                String::new()
            },
            container: self.container.text().trim().to_owned(),
            key: String::new(),
        };
        let uri = base
            .with_typed_key(&self.folder.text())
            .map_err(|problem| (problem.translated(), Some(self.folder.clone())))?;
        uri.validate().map_err(|problem| {
            let row = match problem {
                UriProblem::MissingHost | UriProblem::InvalidAccount => &self.account,
                UriProblem::InvalidKey | UriProblem::InvalidCharacters => &self.folder,
                _ => &self.container,
            };
            (problem.translated(), Some(row.clone()))
        })?;
        Ok(uri)
    }

    /// The location as entered: `base` (an existing location, or a new one)
    /// with the address and settings of the rows, named `name` (or after the
    /// address when empty).
    pub fn entered_location(
        &self,
        mut base: NetworkLocation,
        name: &str,
    ) -> Result<NetworkLocation, (String, Option<adw::EntryRow>)> {
        let uri = self.entered_uri()?;
        let provider = uri.provider;
        base.uri = uri.to_uri();
        base.name = if name.trim().is_empty() {
            uri.default_name()
        } else {
            name.trim().to_owned()
        };
        let text = |row: &adw::EntryRow| {
            let text = row.text().trim().to_owned();
            (!text.is_empty()).then_some(text)
        };
        base.endpoint = text(&self.endpoint);
        let s3 = provider == CloudProvider::S3;
        base.region = if s3 { text(&self.region) } else { None };
        base.path_style = s3 && self.path_style.is_active();
        base.credential = self.selected_mode();
        base.username = if s3 && self.uses_keys() {
            text(&self.key_id)
        } else {
            None
        };
        if s3 && self.uses_keys() && base.username.is_none() {
            return Err((
                gettext("Enter the access key ID."),
                Some(self.key_id.clone()),
            ));
        }
        base.validate().map_err(|problem| {
            let row = match problem {
                LocationProblem::InvalidUsername => Some(self.key_id.clone()),
                LocationProblem::Uri(UriProblem::InvalidEndpoint) => Some(self.endpoint.clone()),
                LocationProblem::Uri(UriProblem::InvalidRegion) => Some(self.region.clone()),
                LocationProblem::Uri(_) => Some(self.container.clone()),
                LocationProblem::MissingName => None,
            };
            (problem.translated(), row)
        })?;
        Ok(base)
    }
}
