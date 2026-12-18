use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use session::{Method, Scope};

use crate::client::Graph;
use crate::error::{Error, Result};
use crate::files::{DriveFolder, FILES_SCOPE};
use crate::urls;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "RawEntry")]
pub struct DriveEntry {
    pub drive_id: String,
    pub id: String,
    pub name: String,
    pub web_url: String,
    pub size: u64,
    pub modified_at: Option<DateTime<Utc>>,
    pub modified_by: Option<String>,
    pub child_count: Option<u64>,
    pub download_url: Option<String>,
}

impl DriveEntry {
    pub fn is_folder(&self) -> bool {
        self.child_count.is_some()
    }

    fn fill_missing_drive_id(&mut self, drive_id: &str) {
        if self.drive_id.is_empty() {
            self.drive_id.push_str(drive_id);
        }
    }

    pub fn folder(&self) -> DriveFolder {
        DriveFolder {
            drive_id: self.drive_id.clone(),
            item_id: self.id.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEntry {
    id: String,
    name: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    size: u64,
    last_modified_date_time: Option<DateTime<Utc>>,
    last_modified_by: Option<RawActor>,
    folder: Option<RawFolder>,
    #[serde(default, rename = "@microsoft.graph.downloadUrl")]
    download_url: Option<String>,
    parent_reference: Option<RawParent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelLibrary {
    pub library: DriveEntry,
    pub folder: DriveEntry,
}

// Graph names the root of every drive "root", so the library root needs no extra request.
const DRIVE_ROOT_ID: &str = "root";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FolderParent {
    parent_reference: Option<ParentPath>,
}

#[derive(Deserialize)]
struct ParentPath {
    id: Option<String>,
    path: Option<String>,
}

/// The web URL of the drive root, from a folder's URL and its parent path such as
/// `/drives/b!x/root:` or `/drives/b!x/root:/Team/Sub`.
fn library_web_url(folder_url: &str, parent_path: Option<&str>) -> String {
    let depth = parent_path
        .and_then(|path| path.split_once("root:"))
        .map_or(0, |(_, rest)| {
            rest.split('/').filter(|part| !part.is_empty()).count()
        });
    let mut url = folder_url.trim_end_matches('/');
    for _ in 0..=depth {
        match url.rfind('/') {
            Some(at) if !url[..at].ends_with('/') => url = &url[..at],
            _ => break,
        }
    }
    url.to_owned()
}

#[derive(Deserialize)]
struct RawActor {
    user: Option<RawIdentity>,
    application: Option<RawIdentity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIdentity {
    display_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFolder {
    #[serde(default)]
    child_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawParent {
    drive_id: Option<String>,
}

impl From<RawEntry> for DriveEntry {
    fn from(raw: RawEntry) -> Self {
        let modified_by = raw.last_modified_by.and_then(|actor| {
            actor
                .user
                .or(actor.application)
                .and_then(|identity| identity.display_name)
        });
        DriveEntry {
            drive_id: raw
                .parent_reference
                .and_then(|parent| parent.drive_id)
                .unwrap_or_default(),
            id: raw.id,
            name: raw.name,
            web_url: raw.web_url,
            size: raw.size,
            modified_at: raw.last_modified_date_time,
            modified_by,
            child_count: raw.folder.map(|folder| folder.child_count),
            download_url: raw.download_url.filter(|url| !url.is_empty()),
        }
    }
}

impl Graph {
    pub async fn channel_files_root(
        &self,
        team_id: &str,
        channel_id: &str,
    ) -> Result<ChannelLibrary> {
        let body = self
            .get(
                &urls::channel_files_folder(team_id, channel_id),
                &Scope::graph(FILES_SCOPE),
            )
            .await?;
        channel_library(body)
    }

    pub async fn list_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        let mut entries: Vec<DriveEntry> = self
            .get_all(
                &urls::folder_children(&folder.drive_id, &folder.item_id),
                Scope::graph(FILES_SCOPE),
            )
            .await?;
        for entry in &mut entries {
            entry.fill_missing_drive_id(&folder.drive_id);
        }
        Ok(entries)
    }

    /// Moves a file or folder within its drive. Graph refuses with 409 when the target
    /// folder already holds an item of that name, so nothing is renamed or replaced.
    pub async fn move_item(&self, item: &DriveFolder, target: &DriveFolder) -> Result<()> {
        self.session()
            .request(
                Method::Patch,
                &urls::drive_item(&item.drive_id, &item.item_id),
                &Scope::graph(FILES_SCOPE),
                Some(json!({"parentReference": {"id": target.item_id}})),
            )
            .await?;
        Ok(())
    }

    pub async fn create_folder(&self, parent: &DriveFolder, name: &str) -> Result<DriveEntry> {
        let answer = self
            .session()
            .request(
                Method::Post,
                &urls::folder_create(&parent.drive_id, &parent.item_id),
                &Scope::graph(FILES_SCOPE),
                Some(json!({
                    "name": name,
                    "folder": {},
                    "@microsoft.graph.conflictBehavior": "rename",
                })),
            )
            .await?;
        let mut entry: DriveEntry = serde_json::from_value(answer.body)?;
        entry.fill_missing_drive_id(&parent.drive_id);
        Ok(entry)
    }
}

fn channel_library(body: serde_json::Value) -> Result<ChannelLibrary> {
    let parent: FolderParent = serde_json::from_value(body.clone())?;
    let folder: DriveEntry = serde_json::from_value(body)?;
    if folder.drive_id.is_empty() {
        return Err(Error::Upload("the channel folder has no drive".into()));
    }
    let (parent_id, parent_path) = parent
        .parent_reference
        .map_or((None, None), |parent| (parent.id, parent.path));
    // A move needs the real item id of the target, so use it when the parent is the root.
    let at_root = parent_path
        .as_deref()
        .is_some_and(|path| path.ends_with("root:"));
    let library_id = parent_id
        .filter(|_| at_root)
        .unwrap_or_else(|| DRIVE_ROOT_ID.to_owned());
    let library = DriveEntry {
        drive_id: folder.drive_id.clone(),
        id: library_id,
        name: String::new(),
        web_url: library_web_url(&folder.web_url, parent_path.as_deref()),
        size: 0,
        modified_at: None,
        modified_by: None,
        child_count: Some(0),
        download_url: None,
    };
    Ok(ChannelLibrary { library, folder })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use session::Scope;

    use super::*;
    use crate::page::Page;

    fn page(body: serde_json::Value) -> Page<DriveEntry> {
        Page::parse(body, Scope::graph(FILES_SCOPE)).unwrap()
    }

    #[test]
    fn children_parse_files_and_folders() {
        let parsed = page(json!({"value": [
            {
                "id": "f1", "name": "Plans", "webUrl": "https://x/Plans", "size": 0,
                "folder": {"childCount": 3},
                "lastModifiedDateTime": "2026-10-01T08:30:00Z",
                "lastModifiedBy": {"user": {"displayName": "Mara Lindqvist"}},
                "parentReference": {"driveId": "b!d"}
            },
            {
                "id": "i1", "name": "Plan.pdf", "webUrl": "https://x/Plan.pdf", "size": 2048,
                "file": {"mimeType": "application/pdf"},
                "@microsoft.graph.downloadUrl": "https://dl.example/plan",
                "lastModifiedBy": {"application": {"displayName": "Flow"}},
                "parentReference": {"driveId": "b!d"}
            }
        ]}));
        let [folder, file] = parsed.items.as_slice() else {
            panic!("two entries");
        };
        assert!(folder.is_folder());
        assert_eq!(folder.child_count, Some(3));
        assert_eq!(folder.modified_by.as_deref(), Some("Mara Lindqvist"));
        assert_eq!(folder.folder().drive_id, "b!d");
        assert!(!file.is_folder());
        assert_eq!(file.size, 2048);
        assert_eq!(file.modified_by.as_deref(), Some("Flow"));
        assert_eq!(
            file.download_url.as_deref(),
            Some("https://dl.example/plan")
        );
        assert_eq!(file.modified_at, None);
    }

    #[test]
    fn the_channel_folder_brings_its_library_root() {
        let library = channel_library(json!({
            "id": "01CH", "name": "General",
            "webUrl": "https://t.sharepoint.com/sites/Lunch/Shared%20Documents/General",
            "folder": {"childCount": 40},
            "parentReference": {"driveId": "b!d", "id": "01ROOT", "path": "/drives/b!d/root:"}
        }))
        .unwrap();
        assert_eq!(library.folder.name, "General");
        assert_eq!(library.library.folder().drive_id, "b!d");
        assert_eq!(library.library.folder().item_id, "01ROOT");
        assert_eq!(
            library.library.web_url,
            "https://t.sharepoint.com/sites/Lunch/Shared%20Documents"
        );
    }

    #[test]
    fn a_nested_channel_folder_uses_the_root_alias() {
        let library = channel_library(json!({
            "id": "01CH", "name": "General", "webUrl": "https://t/x/Docs/Teams/General",
            "folder": {"childCount": 0},
            "parentReference": {"driveId": "b!d", "id": "01TEAMS", "path": "/drives/b!d/root:/Teams"}
        }))
        .unwrap();
        assert_eq!(library.library.id, "root");
        assert_eq!(library.library.web_url, "https://t/x/Docs");
    }

    #[test]
    fn a_nested_channel_folder_still_finds_the_library_url() {
        assert_eq!(
            library_web_url(
                "https://t.sharepoint.com/sites/x/Docs/Teams/General",
                Some("/drives/b!d/root:/Teams")
            ),
            "https://t.sharepoint.com/sites/x/Docs"
        );
        assert_eq!(
            library_web_url("https://t.sharepoint.com/sites/x/Docs/General", None),
            "https://t.sharepoint.com/sites/x/Docs"
        );
        assert_eq!(library_web_url("https://host", None), "https://host");
    }

    #[test]
    fn listing_fills_missing_drive_ids_and_keeps_explicit_ones() {
        let mut entries = page(json!({"value": [
            {"id": "subfolder", "name": "Subfolder", "folder": {}},
            {"id": "other", "name": "Other", "folder": {}, "parentReference": {"driveId": "other-drive"}}
        ]})).items;
        for entry in &mut entries {
            entry.fill_missing_drive_id("parent-drive");
        }
        assert_eq!(entries[0].folder().drive_id, "parent-drive");
        assert_eq!(entries[1].folder().drive_id, "other-drive");
    }

    #[test]
    fn a_next_link_continues_the_listing() {
        let first = page(json!({
            "value": [{"id": "1", "name": "a"}],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/drives/d/items/i/children?$skiptoken=x"
        }));
        let last = page(json!({"value": [{"id": "2", "name": "b"}]}));
        assert!(first.next_link.is_some());
        assert!(last.next_link.is_none());
    }

    #[test]
    fn listing_keeps_the_download_url_by_not_selecting_fields() {
        let url = urls::folder_children("b!d", "01ABC");
        assert!(url.ends_with("/children?$top=200"));
        assert!(!url.contains("$select"));
    }
}
