use super::settings::{draft_text, location_link};
use super::{Align2, Color32, DEFAULT_PRESET, FilmcraftApp, Reg, Sense, Tokens, builtin_presets, is_export_busy, json, pos2, preset_key, vec2};

// ---------------------------------------------------------------------------------------------
// Quick Export (header)
// ---------------------------------------------------------------------------------------------

/// Presets offered by Quick Export: favourites first, then the common delivery presets.
fn quick_presets(app: &FilmcraftApp) -> Vec<String> {
    let mut v: Vec<String> =
        app.session.export_presets.all().iter().filter(|p| app.session.export_presets.is_favorite(&p.name)).map(|p| p.name.clone()).collect();
    for p in builtin_presets().into_iter().filter(|p| p.category == "Match Source" || p.category == "Web & Social").map(|p| p.name) {
        if !v.contains(&p) {
            v.push(p);
        }
    }
    v
}

/// The Quick Export path for the preset's extension `ext`, or None when `path` already fits. No
/// folder means the default one and no file name the sequence's; another format's extension is
/// swapped and any other kept, so a typed or chosen name survives a preset change.
fn quick_file(app: &FilmcraftApp, path: &str, seq_name: &str, ext: &str) -> Option<String> {
    let p = std::path::Path::new(path);
    let folder = path.ends_with(['/', '\\']);
    let dir = if folder { Some(p) } else { p.parent() }.filter(|d| !d.as_os_str().is_empty());
    let name = if folder { None } else { p.file_name().and_then(std::ffi::OsStr::to_str) }.filter(|n| !n.trim().is_empty());
    let cur = name.and_then(|n| std::path::Path::new(n).extension()).and_then(std::ffi::OsStr::to_str).unwrap_or("");
    if dir.is_some() && name.is_some() && cur.eq_ignore_ascii_case(ext) {
        return None;
    }
    let file = match name {
        // Sequence names come from the project, not from this Quick Export interaction. Keep
        // metadata in one filename component before joining it to the selected/default folder.
        None => format!("{}.{}", filmcraft_engine::export_tools::file_safe(seq_name), ext),
        Some(n) if cur.eq_ignore_ascii_case(ext) => n.to_string(),
        Some(n) if !cur.is_empty() && app.session.export_presets.all().iter().any(|x| x.settings.extension().eq_ignore_ascii_case(cur)) => {
            std::path::Path::new(n).with_extension(ext).to_string_lossy().to_string()
        }
        Some(n) => format!("{n}.{ext}"),
    };
    let dir = dir.map(std::path::Path::to_path_buf).unwrap_or_else(|| filmcraft_engine::export_tools::default_export_dir(&app.session));
    Some(dir.join(file).to_string_lossy().to_string())
}

/// The Quick Export popup under the header button at `anchor`.
pub fn quick_export(app: &mut FilmcraftApp, ctx: &egui::Context, anchor: egui::Pos2) {
    if !app.ui.export.quick_open {
        return;
    }
    let t = app.tokens;
    let Some(seq) = app.session.state.active_sequence else {
        app.ui.export.quick_open = false;
        app.ui.status = tl!("Quick Export: open a sequence first").into();
        return;
    };
    if app.ui.export.quick_preset.is_empty() {
        app.ui.export.quick_preset = app.session.export_queue.quick_preset.clone().unwrap_or_else(|| DEFAULT_PRESET.to_string());
    }
    let preset = app.session.export_presets.find(&app.ui.export.quick_preset);
    let ext = preset.as_ref().map(|p| p.settings.extension()).unwrap_or("mp4");
    let format = preset.as_ref().map(|p| p.settings.format.label()).unwrap_or("MP4");
    let seq_name = app.session.project.item(seq).map(|i| i.name.clone()).unwrap_or_else(|| "Sequence".into());
    if let Some(p) = quick_file(app, &app.ui.export.quick_path, &seq_name, ext) {
        app.ui.export.quick_path = p;
    }
    let path = std::path::Path::new(&app.ui.export.quick_path);
    let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let folder = path.parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
    let est = app
        .session
        .execute("export.resolve", json!({"preset": app.ui.export.quick_preset}))
        .ok()
        .and_then(|v| v["summary"]["estimated_size"].as_str().map(str::to_string));
    let presets = quick_presets(app);
    let mut reg = Reg::default();
    let mut go = false;
    let mut close = false;
    let mut browse = false;
    let mut typed: Option<String> = None;
    let busy = is_export_busy(app);
    let q = &mut app.ui.export;
    let (seq_w, seq_h, seq_fps) =
        app.session.active_sequence().map_or((1920, 1080, 30.0), |s| (s.settings.width, s.settings.height, s.settings.frame_rate.as_f64()));
    // Centred over the window, as New Project is: the same look for starting and for delivering.
    let screen = ctx.content_rect();
    let width = 560.0_f32.min(screen.width() - 40.0).max(320.0);
    let at = egui::pos2(screen.center().x - width / 2.0, (screen.min.y + 90.0).max(anchor.y.min(screen.min.y + 140.0)));
    let area = egui::Area::new(egui::Id::unique("quick-export")).order(egui::Order::Foreground).fixed_pos(at).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).corner_radius(12.0).inner_margin(egui::Margin::same(18)).show(ui, |ui| {
            ui.set_width(width - 36.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(tl!("Export")).font(Tokens::semibold(19.0)).color(t.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let r = ui.add(egui::Button::new("✕").frame(false));
                    reg.add("quickExport.close", r.rect, "Close");
                    close = r.clicked();
                });
            });
            ui.add_space(10.0);
            ui.add_enabled_ui(!busy, |ui| {
                // The picture of what is exported beside its name and folder.
                ui.horizontal(|ui| {
                    let (pic, _) = ui.allocate_exact_size(vec2(150.0, 150.0 * 9.0 / 16.0), Sense::hover());
                    ui.painter().rect_filled(pic, 8.0, t.accent.gamma_multiply(0.35));
                    ui.painter().rect_stroke(pic, 8.0, egui::Stroke::new(1.0, t.separator), egui::StrokeKind::Inside);
                    ui.painter().text(pic.center() - vec2(0.0, 8.0), Align2::CENTER_CENTER, &seq_name, Tokens::semibold(12.5), t.text);
                    ui.painter().text(
                        pic.center() + vec2(0.0, 11.0),
                        Align2::CENTER_CENTER,
                        format!("{seq_w}×{seq_h} · {seq_fps:.2} fps"),
                        Tokens::ui(11.0),
                        t.text_dim,
                    );
                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(tl!("File Name & Location")).color(t.text_dim).size(11.5));
                        typed = draft_text(ui, &mut reg, "quickExport.path", &file_name, tl!("File Name"));
                        let r = location_link(ui, &t, &folder);
                        reg.add("quickExport.location", r.rect, folder.clone());
                        browse = r.clicked();
                    });
                });
                ui.add_space(12.0);
                ui.label(egui::RichText::new(tl!("Format")).color(t.text_dim).size(11.5));
                egui::ScrollArea::vertical().max_height(230.0).show(ui, |ui| {
                    // The presets as cards, one to a row so their whole names show: the chosen one on the accent.
                    let cw = ui.available_width();
                    for pair in presets.chunks(1) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            for name in pair {
                                let on = preset_key(name) == preset_key(&q.quick_preset);
                                let (r, resp) = ui.allocate_exact_size(vec2(cw, 34.0), Sense::click());
                                let fill = if on {
                                    t.accent.gamma_multiply(0.25)
                                } else if resp.hovered() {
                                    t.hover
                                } else {
                                    t.tl_header_bg
                                };
                                ui.painter().rect_filled(r, 8.0, fill);
                                ui.painter().rect_stroke(
                                    r,
                                    8.0,
                                    egui::Stroke::new(if on { 2.0 } else { 1.0 }, if on { t.accent } else { t.separator }),
                                    egui::StrokeKind::Inside,
                                );
                                let p = ui.painter().with_clip_rect(r.shrink(6.0));
                                p.text(
                                    pos2(r.min.x + 12.0, r.center().y),
                                    Align2::LEFT_CENTER,
                                    crate::i18n::t(name),
                                    Tokens::ui(12.0),
                                    if on { t.text } else { t.text_dim },
                                );
                                reg.add(format!("quickExport.preset.{name}"), r, name.clone());
                                if resp.clicked() {
                                    q.quick_preset = name.clone();
                                }
                            }
                        });
                    }
                });
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(tlf!("Estimated file size: {size}", size = est.as_deref().unwrap_or("–"))).color(t.text_dim).size(12.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let r = ui.add(
                            egui::Button::new(egui::RichText::new(tl!("Export")).color(Color32::WHITE))
                                .fill(t.accent)
                                .corner_radius(8.0)
                                .min_size(vec2(104.0, 32.0)),
                        );
                        reg.add("quickExport.go", r.rect, "Export");
                        go = r.clicked();
                        let c = ui.add(egui::Button::new(tl!("Cancel")).corner_radius(8.0).min_size(vec2(104.0, 32.0)));
                        reg.add("quickExport.cancel", c.rect, "Cancel");
                        close |= c.clicked();
                    });
                });
            });
        });
    });
    let clicked_elsewhere = area.response.clicked_elsewhere();
    // the header click that opened the popup is not a click elsewhere
    let toggled = ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("quick-export-toggled")).unwrap_or(false));
    reg.flush(app);
    if let Some(v) = typed {
        // a file name goes in the shown folder; a typed or pasted path replaces both
        app.ui.export.quick_path = if v.contains(['/', '\\']) { v } else { std::path::Path::new(&folder).join(v.trim()).to_string_lossy().to_string() };
    }
    if browse
        && !busy
        && let Some(p) = app.hooks.pick_save_as.as_mut().and_then(|f| f(format, &[ext], &app.ui.export.quick_path))
    {
        app.ui.export.quick_path = p;
    }
    if go && !busy {
        let p = json!({"preset": app.ui.export.quick_preset, "path": app.ui.export.quick_path});
        match app.session.execute("export.quick", p) {
            Ok(v) => app.ui.status = tlf!("Quick Export: {path}", path = v["path"].as_str().unwrap_or("")),
            Err(e) => app.ui.status = e.to_string(),
        }
        close = true;
    }
    if close || crate::widgets::escape_closes(ctx) || (clicked_elsewhere && !toggled) {
        app.ui.export.quick_open = false;
    }
}

/// A left-aligned selectable list row of a fixed width.
pub(super) fn list_row(ui: &mut egui::Ui, t: &Tokens, selected: bool, text: &str, width: f32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click());
    let bg = if selected {
        t.accent
    } else if resp.hovered() {
        t.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(r, 3.0, bg);
    ui.painter().text(pos2(r.min.x + 6.0, r.center().y), Align2::LEFT_CENTER, text, Tokens::ui(12.5), if selected { Color32::WHITE } else { t.text });
    resp
}
