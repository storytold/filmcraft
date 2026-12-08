//! Native extensions must not be silently discarded by earlier project readers.
use super::{FORMAT_ID, FormatError, Migration, Project, ProjectView};
use craft_fcproj_format::{EnvelopeIn, EnvelopeOut};

pub const SCHEMA_VERSION: u32 = craft_fcproj_format::SCHEMA_VERSION + 1;
pub const MIGRATIONS: &[Migration] = &migrations();

const fn migrations() -> [Migration; craft_fcproj_format::SCHEMA_VERSION as usize] {
    let mut steps: [Migration; craft_fcproj_format::SCHEMA_VERSION as usize] = [|value| Ok(value); craft_fcproj_format::SCHEMA_VERSION as usize];
    let mut i = 0;
    while i < craft_fcproj_format::MIGRATIONS.len() {
        steps[i] = craft_fcproj_format::MIGRATIONS[i];
        i += 1;
    }
    steps
}

pub(super) fn encode(project: &Project, view: Option<&ProjectView>, generator: String, pretty: bool) -> Vec<u8> {
    let envelope = EnvelopeOut { format: FORMAT_ID, schema_version: SCHEMA_VERSION, generator, project, view };
    let result = if pretty { serde_json::to_vec_pretty(&envelope) } else { serde_json::to_vec(&envelope) };
    result.unwrap_or_default()
}

pub(super) fn decode(bytes: &[u8]) -> Result<(EnvelopeIn<Project>, u32), FormatError> {
    #[derive(serde::Deserialize)]
    struct Probe {
        schema_version: Option<u32>,
    }
    let probe: Probe = serde_json::from_slice(bytes).map_err(|error| FormatError::Corrupt(error.to_string()))?;
    if probe.schema_version == Some(SCHEMA_VERSION) {
        #[derive(serde::Deserialize)]
        struct Identity {
            format: Option<String>,
        }
        let identity: Identity = serde_json::from_slice(bytes).map_err(|error| FormatError::Corrupt(error.to_string()))?;
        if identity.format.as_deref().is_some_and(|format| format != FORMAT_ID) {
            return Err(FormatError::NotAProject("unexpected format identity".into()));
        }
        return serde_json::from_slice(bytes).map(|env| (env, SCHEMA_VERSION)).map_err(|error| FormatError::Corrupt(error.to_string()));
    }
    if let Some(found) = probe.schema_version
        && found > SCHEMA_VERSION
    {
        return Err(FormatError::TooNew { found, supported: SCHEMA_VERSION });
    }
    craft_fcproj_format::decode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_extensions_require_a_reader_that_preserves_them() {
        let mut project = Project::default();
        project.extensions.insert("fixture".into(), std::sync::Arc::new(serde_json::json!({"draft":"Keep this chat"})));
        let bytes = encode(&project, None, "fixture".into(), false);
        assert!(matches!(craft_fcproj_format::decode::<Project>(&bytes), Err(FormatError::TooNew { .. })));
        assert_eq!(decode(&bytes).unwrap().0.project.extensions, project.extensions);
        assert_eq!(MIGRATIONS.len() as u32 + 1, SCHEMA_VERSION);
        let migrated = super::super::migrate_with(
            MIGRATIONS,
            serde_json::json!({"schema_version":craft_fcproj_format::SCHEMA_VERSION,"project":{}}),
            craft_fcproj_format::SCHEMA_VERSION,
        )
        .unwrap();
        assert_eq!(migrated["schema_version"], SCHEMA_VERSION);
    }
}
