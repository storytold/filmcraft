//! Show the report for a timeline import that completed with changes or offline media.

use craft::ui::dialog::Prompt;
use craft::ui::sections::{DialogRole, FooterButton};
use serde_json::Value;

use crate::FilmcraftApp;

#[derive(Clone, Debug)]
pub(crate) struct ImportDetails {
    source: Option<String>,
    report: Vec<String>,
    offline_media: Vec<String>,
}

impl ImportDetails {
    fn from_document(document: &Value) -> Option<Self> {
        let lines = |key| document.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>();
        let report = lines("report");
        let offline_media = lines("offlineMedia");
        if report.is_empty() && offline_media.is_empty() {
            return None;
        }
        let source = document["path"].as_str().or_else(|| document["format"].as_str()).map(str::to_owned);
        Some(Self { source, report, offline_media })
    }
}

impl FilmcraftApp {
    /// Present the details from a completed import. File pickers and drops can deliver several documents at once.
    pub fn show_timeline_import_details(&mut self, result: &Value) {
        if let Some(documents) = result.get("documents").and_then(Value::as_array) {
            self.ui.timeline_import_details.extend(documents.iter().filter_map(ImportDetails::from_document));
        }
    }
}

pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let reports = &app.ui.timeline_import_details;
    if reports.is_empty() {
        return;
    }
    let lines = reports.iter().flat_map(|document| {
        document
            .source
            .iter()
            .cloned()
            .chain(document.report.iter().cloned())
            .chain((!document.offline_media.is_empty()).then(|| tl!("Media unavailable during import").to_string()))
            .chain(document.offline_media.iter().cloned())
    });
    let mut still_open = true;
    let prompt = Prompt::new(tl!("Timeline Import Details"), tl!("FilmCraft found changes or unavailable media during import."))
        .automation_key("timelineImport.details")
        .opened(craft::ui::contract::Bind::bound(&mut still_open))
        .answers([FooterButton::new(tl!("Close"), DialogRole::Cancel).key("close")])
        .lines(lines.map(Into::into));
    let answer = craft::ui::runtime::env::with_env(ui, crate::panels::dialogs::small_window, |ui| prompt.show(ui));
    if answer.picked.is_some() || answer.closed.is_some() || !still_open {
        app.ui.timeline_import_details.clear();
    }
}
