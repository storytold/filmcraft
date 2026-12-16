//! Help ▸ About FilmCraft: the framework's About dialog over FilmCraft's name, version, ArtCraft
//! links and the contributor and model credits baked in at build time (`build.rs`). The dialog
//! opens its own links (`Cx::open_url`); its automation ids are `AboutDialog`'s.

use std::sync::LazyLock;

use craft::behavior::IconId;
use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{AboutColumn, AboutDialog, AboutImage, AboutInfo, AboutLayout, AboutLink, Contributor, Credits, ModelCredit};

use crate::FilmcraftApp;
use crate::links;

/// A contributor row of the generated table: commit stats and, only when that person chose them
/// in a verified people.toml entry, their names. An empty `first_commit` is a contributor with
/// pull requests but no commits.
struct Row {
    login: &'static str,
    display_name: Option<&'static str>,
    real_name: Option<&'static str>,
    prs: u64,
    commits: u64,
    lines_added: u64,
    lines_deleted: u64,
    binary_added: u64,
    binary_deleted: u64,
    first_commit: &'static str,
    last_commit: &'static str,
}

/// A model row of the generated table: the work credited to one AI model version.
struct ModelRow {
    company: &'static str,
    model: &'static str,
    version: &'static str,
    commits: u64,
    lines_added: u64,
    lines_deleted: u64,
}

// `TOTAL_COMMITS`, `CONTRIBUTORS: &[Row]` and `MODELS: &[ModelRow]`, written by `build.rs`.
include!(concat!(env!("OUT_DIR"), "/credits.rs"));

/// The credits tables, mapped from the generated rows once.
static CREDITS: LazyLock<Credits> = LazyLock::new(|| {
    let contributors: Vec<Contributor> = CONTRIBUTORS
        .iter()
        .map(|row| {
            let mut contributor = Contributor::new(row.login)
                .profile(format!("https://github.com/{}", row.login))
                .counts(row.prs, row.commits)
                .lines(row.lines_added, row.lines_deleted)
                .binary(row.binary_added, row.binary_deleted)
                .active(row.first_commit, row.last_commit);
            if let Some(name) = row.display_name {
                contributor = contributor.display_name(name);
            }
            if let Some(name) = row.real_name {
                contributor = contributor.real_name(name);
            }
            contributor
        })
        .collect();
    let models: Vec<ModelCredit> =
        MODELS.iter().map(|row| ModelCredit::new(row.company, row.model, row.version).work(row.commits, row.lines_added, row.lines_deleted)).collect();
    Credits::new(contributors, models, TOTAL_COMMITS)
});

/// No contributors and no models: what the dialog shows while the control channel holds
/// `aboutCredits: "empty"`.
static NO_CREDITS: LazyLock<Credits> = LazyLock::new(Credits::default);

/// Draws the dialog while it is open; true while it stays open (OK, Enter, Escape and the close
/// box close it).
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) -> bool {
    let info = info();
    let credits = if app.holds.credits_empty { &*NO_CREDITS } else { credits() };
    let mut open = true;
    let out = AboutDialog::new(&info, credits)
        // production's About: a narrow column from the start edge, the Discord button across it, the links one to a line
        .layout(AboutLayout::Column)
        .column(AboutColumn::Start)
        // the dialog opens a link itself (`Cx::open_url`'s route), as production's About did
        .open_links(true)
        .opened(Bind::bound(&mut open))
        .show(ui);
    open && out.closed.is_none()
}

/// The ArtCraft wordmark, black on a light interface and white on a dark one: the one source of
/// it, for the About dialog and the Import screen.
pub(crate) fn wordmark() -> AboutImage {
    AboutImage::svg("ArtCraft", include_bytes!("../../../../docs/brand/artcraft-logo.svg"))
        .dark(include_bytes!("../../../../docs/brand/artcraft-logo-white.svg"))
}

/// The name, version and links the dialog shows: the ArtCraft Discord first and accented, then
/// the websites and the source links, then the licence line.
pub(crate) fn info() -> AboutInfo {
    let globe = || IconId::new("globe");
    let code = || IconId::new("code");
    AboutInfo::new(
        crate::os_window::name(),
        tl!("A clean-room, pure-Rust non-linear video editor. Part of the ArtCraft family.").to_owned(),
        crate::os_window::display_version(),
    )
    .mark(wordmark())
    .community(AboutLink::new(tl!("Join the ArtCraft Discord").to_owned(), links::DISCORD).icon(IconId::new("chat")))
    .links([
        AboutLink::new("getartcraft.com", links::WEBSITE).icon(globe()),
        AboutLink::new(tl!("FilmCraft on getartcraft.com").to_owned(), links::APP_PAGE).icon(globe()),
        AboutLink::new(tl!("Source code on GitHub").to_owned(), links::GITHUB).icon(code()),
        AboutLink::new(tl!("Report an issue").to_owned(), links::ISSUES).icon(code()),
    ])
    .built_with(tl!("MIT OR Apache-2.0. Fonts: Inter, Noto Serif and JetBrains Mono (SIL OFL 1.1).").to_owned())
}

/// The contributor and model credits baked in at build time.
pub(crate) fn credits() -> &'static Credits {
    &CREDITS
}
