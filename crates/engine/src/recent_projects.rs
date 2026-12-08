//! The recent projects with their details, as the Import page lists them.
//!
//! | Id | What |
//! |---|---|
//! | `file.recentProjects` | the recent projects, newest first: name, type, folder, size and date modified |
//!
//! The list is `GeneralPrefs::recent_projects` (File ▸ Open Recent); each file's size and date come
//! from the host ([`Services::file_entry`]), so a host that cannot tell leaves them unknown.

use serde::Serialize;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always};
use crate::{Result, Services, Session};

/// One recent project and what the host knows of its file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentProject {
    /// The file's full path, as File ▸ Open Recent keeps it.
    pub path: String,
    /// The file name.
    pub name: String,
    /// The folder the file is in.
    pub folder: String,
    /// The file name's extension, lower case (`fcproj`); empty when it has none.
    pub extension: String,
    /// The file is there: `Some(false)` when the host found nothing at the path, `None` when it
    /// cannot tell.
    pub exists: Option<bool>,
    /// Size in bytes.
    pub size: Option<u64>,
    /// Modification time, in seconds since the Unix epoch.
    pub modified: Option<u64>,
}

/// The recent projects, newest first, each with what `services` can tell of its file.
pub fn recent_projects(paths: &[String], services: &dyn Services) -> Vec<RecentProject> {
    paths
        .iter()
        .map(|path| {
            let p = std::path::Path::new(path);
            let name = p.file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
            let folder = p.parent().map(|f| f.display().to_string()).unwrap_or_default();
            let extension = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let mut project = RecentProject { path: path.clone(), name, folder, extension, ..Default::default() };
            match services.file_entry(path) {
                Some(Ok(entry)) if !entry.is_dir => {
                    project.exists = Some(true);
                    project.size = entry.size;
                    project.modified = entry.modified;
                }
                // a folder where the project was is not the project
                Some(Ok(_)) => project.exists = Some(false),
                Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => project.exists = Some(false),
                Some(Err(_)) | None => {}
            }
            project
        })
        .collect()
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!({"projects": recent_projects(&s.prefs.general.recent_projects, &*s.services)}))
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "file.recentProjects",
        label: "Recent Projects",
        menu: &[],
        shortcut: None,
        params: "{}",
        enabled: always,
        run: list,
        journal: false,
        named: crate::commands::NamedKeys::NONE,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_browser::DirEntry;

    /// A host that knows two files: a project and a folder.
    struct Files;
    impl Services for Files {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string()))
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn file_entry(&self, path: &str) -> Option<std::io::Result<DirEntry>> {
            Some(match path {
                "/work/cut.fcproj" => Ok(DirEntry { name: "cut.fcproj".into(), is_dir: false, size: Some(2048), modified: Some(1_700_000_000) }),
                "/work/folder.fcproj" => Ok(DirEntry { name: "folder.fcproj".into(), is_dir: true, size: None, modified: Some(1) }),
                _ => Err(std::io::ErrorKind::NotFound.into()),
            })
        }
    }

    #[test]
    fn recent_projects_carry_what_the_host_knows_of_each_file() {
        let paths = ["/work/cut.fcproj", "/gone/old.FCPROJ", "/work/folder.fcproj"].map(String::from);
        let rows = recent_projects(&paths, &Files);
        assert_eq!(rows.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), paths, "in the list's order");
        assert_eq!((rows[0].exists, rows[0].size, rows[0].modified), (Some(true), Some(2048), Some(1_700_000_000)));
        assert_eq!((rows[0].name.as_str(), rows[0].folder.as_str()), ("cut.fcproj", "/work"));
        assert_eq!((rows[1].exists, rows[1].size, rows[1].extension.as_str()), (Some(false), None, "fcproj"), "a missing file is marked, its type still read");
        assert_eq!((rows[2].exists, rows[2].modified), (Some(false), None), "a folder at the path is not the project");
    }

    /// A host that cannot look at a file's details (the default).
    struct Blind;
    impl Services for Blind {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string()))
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_host_that_cannot_tell_leaves_the_details_unknown() {
        let rows = recent_projects(&["/work/cut.fcproj".into()], &Blind);
        assert_eq!((rows[0].exists, rows[0].size, rows[0].modified), (None, None, None));
    }
}
