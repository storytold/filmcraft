use super::{AgentKey, Approval, Host, Mode, Wingman, compact, math_preview, mermaid, message_math, provider, transcript};
use egui::{Key, RichText, Ui};

fn literal(ui: &mut Ui, text: &str, refs: &[&str]) {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::TextStyle::Body.resolve(ui.style());
    let normal = ui.visuals().text_color();
    let link = ui.visuals().hyperlink_color;
    let mut at = 0;
    for (i, _) in text.match_indices('@') {
        if i < at || text[..i].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let name = text[i + 1..].split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-').next().unwrap_or("");
        if !refs.iter().any(|r| r.trim_start_matches('@') == name) {
            continue;
        }
        job.append(&text[at..i], 0., egui::TextFormat::simple(font.clone(), normal));
        at = i + 1 + name.len();
        job.append(&text[i..at], 0., egui::TextFormat::simple(font.clone(), link));
    }
    job.append(&text[at..], 0., egui::TextFormat::simple(font, normal));
    ui.add(egui::Label::new(job).wrap().selectable(true));
}
fn prose(ui: &mut Ui, text: &str, refs: &[&str]) {
    if text.is_empty() {
        return;
    }
    let mut pos = 0;
    for span in message_math::spans(text, 12, 0, &[]) {
        if pos < span.outer.start {
            literal(ui, &text[pos..span.outer.start], refs);
        }
        let src = &text[span.body];
        let result = if span.display { math_preview::show(ui, src) } else { math_preview::inline(ui, src) };
        if result.is_err() {
            literal(ui, &text[span.outer.clone()], refs);
        }
        pos = span.outer.end;
    }
    if pos < text.len() {
        literal(ui, &text[pos..], refs);
    }
}
fn rich(ui: &mut Ui, text: &str, refs: &[&str]) {
    const MAX: usize = 32 * 1024;
    let end = text.floor_char_boundary(text.len().min(MAX));
    let shown = &text[..end];
    let mut offset = 0;
    let mut start = 0;
    let mut fence = None;
    for line in shown.split_inclusive('\n') {
        let next = offset + line.len();
        let clean = line.trim();
        if let Some((lang, body)) = fence {
            if clean == "```" {
                ui.push_id(offset, |ui| block(ui, lang, &shown[body..offset]));
                fence = None;
                start = next;
            }
        } else if let Some(lang) = clean.strip_prefix("```") {
            prose(ui, &shown[start..offset], refs);
            fence = Some((lang, next));
        }
        offset = next;
    }
    if let Some((lang, body)) = fence {
        block(ui, lang, &shown[body..]);
    } else {
        prose(ui, &shown[start..], refs);
    }
    if end < text.len() {
        ui.weak("Preview limited to 32 KiB.");
        if ui.small_button("Copy full message").clicked() {
            ui.ctx().copy_text(text.to_owned());
        }
    }
}
fn block(ui: &mut Ui, lang: &str, body: &str) {
    if ui.small_button("Copy code").clicked() {
        ui.ctx().copy_text(body.to_owned());
    }
    let rendered = match lang {
        "mermaid" => mermaid::show(ui, body).is_ok(),
        "math" | "latex" | "tex" => math_preview::show(ui, body.trim()).is_ok(),
        _ => false,
    };
    let source = |ui: &mut Ui| {
        use egui_extras::syntax_highlighting::{CodeTheme, highlight};
        let src = &body[..body.floor_char_boundary(body.len().min(8192))];
        let theme = CodeTheme::from_style(ui.style());
        let job = highlight(ui.ctx(), ui.style(), &theme, src, lang);
        ui.add(egui::Label::new(job).wrap().selectable(true));
    };
    if rendered {
        ui.collapsing("Source", source);
    } else {
        source(ui);
    }
}
impl Wingman {
    /// Render inside the host's resizable right dock, on the editor thread.
    pub fn show(&mut self, ui: &mut Ui, host: &mut impl Host) {
        let ctx = ui.ctx().clone();
        if !self.loaded {
            self.reload();
        }
        self.tick(host, &ctx);
        let idle = self.turn.is_none();
        ui.horizontal_wrapped(|ui| {
            ui.heading("Wingman");
            if ui.small_button("New chat").clicked() {
                self.fresh();
            }
            if !self.archives.is_empty() {
                let mut next = None;
                ui.menu_button("History", |ui| {
                    for (i, t) in self.archives.iter().enumerate() {
                        if ui
                            .add_enabled(idle && t.owner == self.agents.get(self.selected).map(AgentKey::from), egui::Button::new(&t.title))
                            .clicked()
                        {
                            next = Some(i);
                            ui.close();
                        }
                    }
                });
                if let Some(t) = next.and_then(|i| self.archives.remove(i)) {
                    self.fresh();
                    self.thread = t;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Settings JSON").clicked()
                && let Err(e) = provider::open_config()
            {
                self.note = e;
            }
            if ui.add_enabled(idle, egui::Button::new("Reload")).clicked() {
                self.reload();
            }
            if ui.add_enabled(idle && self.discovery.is_none(), egui::Button::new("Find models")).clicked() {
                match provider::discover(ctx.clone()) {
                    Ok(d) => self.discovery = Some(d),
                    Err(e) => self.note = e,
                }
            }
        });
        if self.agents.is_empty() {
            ui.label("Configure a provider in wingman.json, then reload or find models.");
        }
        ui.add_enabled_ui(idle, |ui| {
            let mut idx = self.selected;
            egui::ComboBox::from_label("Agent").selected_text(self.agents.get(idx).map_or("Choose an agent", |a| &a.name)).show_ui(ui, |ui| {
                for (i, a) in self.agents.iter().enumerate() {
                    ui.selectable_value(&mut idx, i, &a.name).on_hover_text(format!("{} · {}", a.provider, a.model));
                }
            });
            if idx != self.selected {
                self.fresh();
                self.selected = idx;
                self.mode = Mode::initial(self.agents.get(idx));
            }
            if let Some(a) = self.agents.get(idx) {
                ui.weak(format!("{} · {}", if a.is_loopback { "Local" } else { "Remote" }, a.endpoint));
            }
            ui.horizontal_wrapped(|ui| {
                let mut mode = self.mode;
                egui::ComboBox::from_label("Access").selected_text(mode.label()).show_ui(ui, |ui| {
                    for m in [Mode::Chat, Mode::Read, Mode::Edit, Mode::Mcp] {
                        ui.selectable_value(&mut mode, m, m.label());
                    }
                });
                self.change_mode(mode);
                if let Some(a) = self.agents.get_mut(idx) {
                    a.thinking.picker(ui, crate::i18n::Language);
                }
            });
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_label("Approval").selected_text(self.approval.label()).show_ui(ui, |ui| {
                    for p in [Approval::Ask, Approval::AlwaysAllow] {
                        ui.selectable_value(&mut self.approval, p, p.label());
                    }
                });
                let limit = |v: Option<usize>| v.map_or_else(|| "Unlimited".into(), |n| n.to_string());
                egui::ComboBox::from_label("Tool rounds").selected_text(limit(self.tool_rounds.0)).show_ui(ui, |ui| {
                    for n in [Some(4), Some(8), Some(12), Some(24), Some(48), None] {
                        ui.selectable_value(&mut self.tool_rounds.0, n, limit(n));
                    }
                });
            });
            if let Some(a) = self.agents.get_mut(idx) {
                let auto = format!("{} · {}", if a.known_context().is_some() { "Automatic" } else { "Local estimate" }, a.default_context());
                egui::ComboBox::from_label("Context").selected_text(a.context_choice.map_or_else(|| auto.clone(), |n| n.to_string())).show_ui(
                    ui,
                    |ui| {
                        ui.selectable_value(&mut a.context_choice, None, auto);
                        for n in [2048, 4096, 8192, 16384, 32768, 65536, 131072, 262144, 524288, 1048576, 2097152] {
                            if a.allows_context_choice(n) {
                                ui.selectable_value(&mut a.context_choice, Some(n), n.to_string());
                            }
                        }
                    },
                );
            }
        });
        if self.mode == Mode::Mcp {
            ui.collapsing("MCP servers", |ui| self.mcp.ui(ui, crate::i18n::Language, idle));
        }
        if let Some(a) = self.agents.get(self.selected) {
            let used = self.turn.as_ref().map_or_else(|| self.thread.retained(), |t| t.estimated);
            meter(ui, used, compact::budget(a));
        }
        if !self.note.is_empty() {
            ui.colored_label(ui.visuals().warn_fg_color, &self.note);
        }
        ui.separator();
        let refs = host.references();
        let space = (ui.available_height() - if self.pending().is_some() { 180. } else { 110. }).max(70.);
        egui::ScrollArea::vertical().id_salt("wingman_transcript").stick_to_bottom(true).max_height(space).show(ui, |ui| {
            for (i, l) in self.thread.log.iter().enumerate() {
                ui.push_id(i, |ui| {
                    if let Some(details) = &l.details {
                        egui::CollapsingHeader::new(format!("{} · {}", l.speaker, l.text))
                            .id_salt(("result", i, self.show_tools))
                            .default_open(self.show_tools)
                            .show(ui, |ui| {
                                if ui.small_button("Copy result").clicked() {
                                    ctx.copy_text(details.clone());
                                }
                                ui.monospace(&details[..details.floor_char_boundary(details.len().min(8192))]);
                            });
                    } else if l.speaker != "Thinking" || self.show_thinking {
                        ui.strong(l.speaker);
                        rich(ui, &l.text, refs);
                    }
                });
            }
            if let Some(t) = &self.turn {
                if t.maintenance.is_some() {
                    ui.weak("Summarizing earlier exchanges…");
                }
                let (why, answer) = transcript::assistant_parts(&t.thinking, &t.partial, false);
                if self.show_thinking && !why.is_empty() {
                    ui.weak(why);
                }
                if !answer.is_empty() {
                    rich(ui, answer, refs);
                }
            }
        });
        if let Some(c) = self.pending() {
            ui.separator();
            ui.strong(format!("Allow {}?", c.name));
            ui.small(format!("{} · {}", host.app_name(), self.agents.get(self.selected).map_or("", |a| &a.name)));
            if !c.plan_outline().is_empty() {
                ui.label(c.plan_outline());
            }
            egui::ScrollArea::vertical().id_salt("wingman_pending").max_height(60.).show(ui, |ui| {
                ui.monospace(c.preview());
            });
            ui.horizontal(|ui| {
                if ui.button("Allow once").clicked() {
                    self.decide(host, true, &ctx);
                }
                if ui.button("Decline").clicked() {
                    self.decide(host, false, &ctx);
                }
            });
        }
        let mut send = false;
        let mut complete = false;
        let composer_id = ui.make_persistent_id("wingman_draft");
        if ctx.memory(|m| m.has_focus(composer_id)) {
            if let Some(range) = egui::TextEdit::load_state(&ctx, composer_id).and_then(|s| s.cursor.char_range()).filter(|r| r.is_empty()) {
                let cursor = self.draft.char_indices().nth(range.primary.index.into()).map_or(self.draft.len(), |(b, _)| b);
                complete = completions(&self.draft, cursor, refs).is_some() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab));
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::O)) {
                self.show_tools = !self.show_tools;
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::T)) {
                self.show_thinking = !self.show_thinking;
            }
            if idle && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
                send = true;
            }
        }
        let mut output = egui::TextEdit::multiline(&mut self.draft)
            .id(composer_id)
            .char_limit(256 * 1024)
            .desired_width(f32::INFINITY)
            .desired_rows(2)
            .hint_text("Message Wingman · @ to attach context")
            .show(ui);
        if let Some(range) = output.cursor_range.filter(|r| r.is_empty())
            && output.response.has_focus()
        {
            let cursor = self.draft.char_indices().nth(range.primary.index.into()).map_or(self.draft.len(), |(b, _)| b);
            if let Some((start, choices)) = completions(&self.draft, cursor, refs) {
                let mut pick = None;
                ui.horizontal_wrapped(|ui| {
                    for &v in &choices {
                        if ui.small_button(v).clicked() {
                            pick = Some(v);
                        }
                    }
                });
                if complete {
                    pick = choices.first().copied();
                }
                if let Some(v) = pick {
                    let token = format!("@{} ", v.trim_start_matches('@'));
                    self.draft.replace_range(start..cursor, &token);
                    let cc = egui::text::CCursor::new(self.draft[..start + token.len()].chars().count());
                    output.state.cursor.set_char_range(Some(egui::text::CCursorRange::one(cc)));
                    output.state.store(&ctx, composer_id);
                    output.response.request_focus();
                }
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(idle && !self.draft.trim().is_empty(), egui::Button::new("Send")).clicked() {
                send = true;
            }
            if ui.add_enabled(!idle, egui::Button::new("Stop")).clicked() {
                self.stop();
            }
            ui.toggle_value(&mut self.show_tools, "Tool details");
            ui.toggle_value(&mut self.show_thinking, "Thinking");
        });
        if send && let Err(e) = self.submit(host, &ctx) {
            self.note = e;
        }
    }
}
fn completions<'a>(text: &str, cursor: usize, refs: &'a [&str]) -> Option<(usize, Vec<&'a str>)> {
    let before = text.get(..cursor)?;
    let start = before.rfind('@')?;
    if before[..start].chars().next_back().is_some_and(|c| !c.is_whitespace() && !matches!(c, '(' | '[')) {
        return None;
    }
    let prefix = &before[start + 1..];
    if prefix.chars().any(|c| !c.is_alphanumeric() && c != '_' && c != '-') {
        return None;
    }
    let choices: Vec<_> = refs.iter().copied().filter(|r| r.trim_start_matches('@').starts_with(prefix)).take(12).collect();
    (!choices.is_empty()).then_some((start, choices))
}
fn meter(ui: &mut Ui, used: usize, total: usize) {
    let frac = if total == 0 { 0. } else { (used as f32 / total as f32).min(1.) };
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(18., 18.), egui::Sense::hover());
        let p = ui.painter();
        let c = rect.center();
        p.circle_stroke(c, 7., egui::Stroke::new(1., ui.visuals().weak_text_color()));
        if frac > 0. {
            let pts = (0..=24)
                .map(|n| {
                    let a = std::f32::consts::TAU * frac * n as f32 / 24. - std::f32::consts::FRAC_PI_2;
                    c + 7. * egui::vec2(a.cos(), a.sin())
                })
                .collect();
            p.add(egui::Shape::line(pts, egui::Stroke::new(2., ui.visuals().hyperlink_color)));
        }
        ui.label(RichText::new(format!("Context · {:.0}%", frac * 100.)).small())
            .on_hover_text(format!("Estimated {used} / {total} input tokens; room for the reply is reserved."));
    });
}
