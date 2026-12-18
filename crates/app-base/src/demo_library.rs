use std::collections::HashMap;

use chrono::{Duration, Utc};
use teams_core::DriveEntry;

const DEMO_SITE: &str = "https://demo.sharepoint.example/sites/demo";
const LIBRARY_ROOT_ID: &str = "demo-library";
const AUTHORS: [&str; 4] = [
    "Mara Lindqvist",
    "Jonas Ortega",
    "Priya Nair",
    "Tobias Klein",
];
const ROOT_FILES: [(&str, u64); 6] = [
    ("Roadmap-Q4.pptx", 3_412_000),
    ("Release-Checklist-Q4.xlsx", 48_213),
    ("Rollout-Plan.pdf", 2_306_867),
    ("Postmortem-Draft.docx", 91_400),
    ("Screenshots.zip", 12_880_000),
    ("Staging-dashboard.png", 48_200),
];
const SPEC_FILES: [(&str, u64); 2] = [("API-Design.pdf", 812_000), ("Data-model.xlsx", 64_300)];
const NOTE_FILES: [(&str, u64); 2] = [
    ("Weekly-sync-notes.docx", 38_900),
    ("Retro-2026-10.pdf", 205_000),
];
const YEAR_FILES: [(&str, u64); 1] = [("Settings-spec-v3.docx", 120_500)];

#[derive(Default)]
pub struct DemoLibrary {
    children: HashMap<String, Vec<DriveEntry>>,
    next_id: u64,
}

impl DemoLibrary {
    pub fn root(&mut self, channel_id: &str, channel_name: &str) -> DriveEntry {
        let root_id = format!("{channel_id}-root");
        if !self.children.contains_key(&root_id) {
            self.fill(&root_id);
            let folder = self.entry(&root_id, channel_name, Some(0), 0);
            self.children
                .entry(LIBRARY_ROOT_ID.to_owned())
                .or_default()
                .push(folder);
        }
        self.entry(&root_id, channel_name, Some(0), 0)
    }

    /// The document library that holds every channel folder opened so far.
    pub fn library_root(&self) -> DriveEntry {
        DriveEntry {
            web_url: format!("{DEMO_SITE}/Shared Documents"),
            ..self.entry(LIBRARY_ROOT_ID, "", Some(0), 0)
        }
    }

    pub fn children(&self, folder_id: &str) -> Vec<DriveEntry> {
        self.children
            .get(folder_id)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| DriveEntry {
                        child_count: entry.child_count.map(|_| {
                            self.children
                                .get(&entry.id)
                                .map_or(0, |inner| inner.len() as u64)
                        }),
                        ..entry.clone()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn create_folder(&mut self, parent_id: &str, name: &str) -> DriveEntry {
        let mut name = name.to_owned();
        let taken = |library: &Self, name: &str| {
            library.children.get(parent_id).is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.name.eq_ignore_ascii_case(name))
            })
        };
        let base = name.clone();
        let mut number = 1;
        while taken(self, &name) {
            number += 1;
            name = format!("{base} {number}");
        }
        let id = self.new_id(parent_id);
        let entry = self.entry(&id, &name, Some(0), 0);
        self.children
            .entry(parent_id.to_owned())
            .or_default()
            .push(entry.clone());
        self.children.insert(id, Vec::new());
        entry
    }

    /// Moves an entry into another folder. Like Graph, it refuses a name that is taken
    /// and a folder moved into itself or one of its own folders.
    pub fn move_entry(&mut self, item_id: &str, target_id: &str) -> Result<(), String> {
        if item_id == target_id || self.contains(item_id, target_id) {
            return Err("a folder cannot go inside itself".to_owned());
        }
        let Some((parent_id, at)) = self.children.iter().find_map(|(parent_id, entries)| {
            let at = entries.iter().position(|entry| entry.id == item_id)?;
            Some((parent_id.clone(), at))
        }) else {
            return Err("the file is gone".to_owned());
        };
        if parent_id == target_id {
            return Ok(());
        }
        let name = &self.children[&parent_id][at].name;
        let taken = self.children.get(target_id).is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry.name.eq_ignore_ascii_case(name))
        });
        if taken {
            return Err("an item with that name is already there".to_owned());
        }
        let entry = self
            .children
            .get_mut(&parent_id)
            .map(|entries| entries.remove(at))
            .expect("found above");
        self.children
            .entry(target_id.to_owned())
            .or_default()
            .push(entry);
        Ok(())
    }

    fn contains(&self, folder_id: &str, item_id: &str) -> bool {
        self.children.get(folder_id).is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry.id == item_id || self.contains(&entry.id, item_id))
        })
    }

    pub fn add_file(&mut self, parent_id: &str, name: &str, size: u64) -> DriveEntry {
        let id = self.new_id(parent_id);
        let entry = self.entry(&id, name, None, size);
        self.children
            .entry(parent_id.to_owned())
            .or_default()
            .push(entry.clone());
        entry
    }

    fn new_id(&mut self, parent_id: &str) -> String {
        self.next_id += 1;
        format!("{parent_id}-{}", self.next_id)
    }

    fn entry(&self, id: &str, name: &str, child_count: Option<u64>, size: u64) -> DriveEntry {
        let age = Duration::hours(3 + (id.len() as i64 * 37) % 400);
        DriveEntry {
            drive_id: "demo-drive".to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
            web_url: format!("{DEMO_SITE}/{id}/{name}"),
            size,
            modified_at: Some(Utc::now() - age),
            modified_by: Some(AUTHORS[id.len() % AUTHORS.len()].to_owned()),
            child_count,
            download_url: None,
        }
    }

    fn fill(&mut self, root_id: &str) {
        let specs = format!("{root_id}-specs");
        let notes = format!("{root_id}-notes");
        let year = format!("{specs}-2026");
        let spec_folder = self.entry(&specs, "Specs", Some(0), 0);
        let note_folder = self.entry(&notes, "Meeting notes", Some(0), 0);
        let year_folder = self.entry(&year, "2026", Some(0), 0);
        let files = |library: &Self, parent: &str, list: &[(&str, u64)]| -> Vec<DriveEntry> {
            list.iter()
                .map(|(name, size)| library.entry(&format!("{parent}-{name}"), name, None, *size))
                .collect()
        };
        let mut root = vec![spec_folder, note_folder];
        root.extend(files(self, root_id, &ROOT_FILES));
        let mut spec_children = vec![year_folder];
        spec_children.extend(files(self, &specs, &SPEC_FILES));
        let note_children = files(self, &notes, &NOTE_FILES);
        let year_children = files(self, &year, &YEAR_FILES);
        self.children.insert(root_id.to_owned(), root);
        self.children.insert(specs, spec_children);
        self.children.insert(notes, note_children);
        self.children.insert(year, year_children);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_demo_library_has_folders_files_and_a_nested_folder() {
        let mut library = DemoLibrary::default();
        let root = library.root("demo-channel-1-1", "General");
        let entries = library.children(&root.id);
        assert_eq!(entries.iter().filter(|entry| entry.is_folder()).count(), 2);
        assert_eq!(entries.iter().filter(|entry| !entry.is_folder()).count(), 6);
        let specs = entries.iter().find(|entry| entry.name == "Specs").unwrap();
        assert_eq!(specs.child_count, Some(3));
        let inner = library.children(&specs.id);
        assert!(
            inner
                .iter()
                .any(|entry| entry.is_folder() && entry.child_count == Some(1))
        );
    }

    #[test]
    fn the_library_root_lists_each_channel_folder_once() {
        let mut library = DemoLibrary::default();
        library.root("demo-channel-1-1", "General");
        library.root("demo-channel-1-2", "Design");
        library.root("demo-channel-1-1", "General");
        let names: Vec<String> = library
            .children(&library.library_root().id)
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, ["General", "Design"]);
    }

    #[test]
    fn files_move_into_folders_but_not_onto_a_taken_name_or_into_themselves() {
        let mut library = DemoLibrary::default();
        let root = library.root("demo-channel-1-1", "General");
        let entries = library.children(&root.id);
        let id_of = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .unwrap()
                .id
                .clone()
        };
        let (specs, notes, roadmap) = (
            id_of("Specs"),
            id_of("Meeting notes"),
            id_of("Roadmap-Q4.pptx"),
        );
        library.move_entry(&roadmap, &specs).unwrap();
        assert!(
            library
                .children(&specs)
                .iter()
                .any(|entry| entry.id == roadmap)
        );
        assert!(
            !library
                .children(&root.id)
                .iter()
                .any(|entry| entry.id == roadmap)
        );
        library.add_file(&notes, "Roadmap-Q4.pptx", 1);
        assert!(library.move_entry(&roadmap, &notes).is_err());
        let year = library.children(&specs)[0].id.clone();
        assert!(library.move_entry(&specs, &year).is_err());
        assert!(library.move_entry(&specs, &specs).is_err());
        library
            .move_entry(&specs, &library.library_root().id)
            .unwrap();
        assert!(
            library
                .children(&library.library_root().id)
                .iter()
                .any(|entry| entry.id == specs)
        );
    }

    #[test]
    fn new_folders_get_a_free_name_and_uploads_show_up() {
        let mut library = DemoLibrary::default();
        let root = library.root("demo-channel-1-1", "General");
        let first = library.create_folder(&root.id, "Specs");
        assert_eq!(first.name, "Specs 2");
        library.add_file(&first.id, "a.pdf", 10);
        let listed = library.children(&root.id);
        let created = listed.iter().find(|entry| entry.id == first.id).unwrap();
        assert_eq!(created.child_count, Some(1));
    }
}
