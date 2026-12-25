//! Shared accessibility helpers wrapping `egui::Response::widget_info()` and
//! `egui::Context::accesskit_node_builder()` for Mopper's custom-painted UI.
//!
//! All semantic metadata (roles, names, descriptions, selection/expansion
//! states, and throttled live regions) lives here so `app.rs` stays focused on
//! layout and drawing while screen readers and UI Automation receive complete
//! AccessKit trees.

use eframe::egui::{self, Response, WidgetInfo};

pub use egui::accesskit::{Live, Role, Toggled};

/// Annotate a button or action control with `Role::Button`, an accessible name,
/// enabled state, and an optional description (such as a disabled tooltip).
pub fn button(resp: &Response, label: &str, enabled: bool, description: Option<&str>) {
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.clear_value();
        if !enabled {
            node.set_disabled();
        }
        if let Some(desc) = description.filter(|d| !d.is_empty()) {
            node.set_description(desc);
        }
    });
}

/// Annotate a selectable button (such as a drive chip, drive row, or sort
/// option) with `Role::Button` and programmatic `Toggled::True` / `False`.
pub fn toggle_button(resp: &Response, label: &str, selected: bool) {
    resp.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, label));
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.clear_value();
        node.set_toggled(if selected {
            Toggled::True
        } else {
            Toggled::False
        });
    });
}

/// Annotate an interactive link (replacing `egui::Label`'s default `Role::Label`)
/// with `Role::Link` and an accessible label.
pub fn link(resp: &Response, label: &str) {
    resp.widget_info(|| WidgetInfo::labeled(Role::Link, true, label));
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.clear_value();
    });
}

/// Annotate a checkbox with `Role::CheckBox`, enabled state, and tri-state
/// `Toggled` (`True`, `False`, or `Mixed`).
pub fn checkbox(resp: &Response, label: &str, state: Toggled, enabled: bool) {
    match state {
        Toggled::True => {
            resp.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, true, label))
        }
        Toggled::False => {
            resp.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, false, label))
        }
        Toggled::Mixed => resp.widget_info(|| WidgetInfo::labeled(Role::CheckBox, enabled, label)),
    }
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.clear_value();
        if !enabled {
            node.set_disabled();
        }
        node.set_toggled(state);
    });
}

/// Annotate a collapsible card header or expandable row with
/// `Role::DisclosureTriangle` and `expanded` state.
pub fn disclosure(resp: &Response, label: &str, expanded: bool) {
    resp.widget_info(|| WidgetInfo::labeled(Role::DisclosureTriangle, true, label));
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.clear_value();
        node.set_expanded(expanded);
    });
}

/// Annotate a text input (`egui::TextEdit`) with an explicit accessible name
/// without overwriting its `Role::TextInput` or current text value.
pub fn text_input(resp: &Response, label: &str) {
    if label.is_empty() {
        return;
    }
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.set_label(label);
    });
}

/// Expose custom-painted static text (`Role::Label`) on a non-interactive slot.
pub fn static_text(resp: &Response, text: &str) {
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.set_label(text);
        node.clear_value();
    });
}

/// Attach an accessible description to `resp` (such as a tooltip explanation)
/// when `description` is non-empty, preserving any existing non-empty
/// description and skipping text identical to the node's own label.
pub fn describe(resp: &Response, description: &str) {
    if description.is_empty() {
        return;
    }
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        if node.description().is_some_and(|d| !d.is_empty()) {
            return;
        }
        if node.label() == Some(description) || node.value() == Some(description) {
            return;
        }
        node.set_description(description);
    });
}

/// Annotate a widget that opens a context menu via secondary click or keyboard
/// (`Shift+F10` / `Menu`), exposing `HasPopup::Menu`, `Action::ShowContextMenu`,
/// and a fallback description when no description is already set.
pub fn context_menu_trigger(resp: &Response, hint: &str) {
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.set_has_popup(egui::accesskit::HasPopup::Menu);
        node.add_action(egui::accesskit::Action::ShowContextMenu);
        if !hint.is_empty()
            && !node.description().is_some_and(|d| !d.is_empty())
            && node.label() != Some(hint)
            && node.value() != Some(hint)
        {
            node.set_description(hint);
        }
    });
}

/// Expose a heading (`Role::Heading`) with a one-based hierarchical `level`
/// (`1` = top-level `<h1>`, `2` = major section, `3` = subsection).
///
/// AccessKit's [`egui::accesskit::Node::set_level`] is zero-based (unlike ARIA
/// `aria-level`), so one-based caller levels are converted via
/// `level.saturating_sub(1)`.
pub fn heading(resp: &Response, label: &str, level: usize) {
    debug_assert!(level >= 1, "heading level must be 1-based (got {level})");
    resp.widget_info(|| WidgetInfo::labeled(Role::Heading, true, label));
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.set_role(Role::Heading);
        node.set_label(label);
        node.clear_value();
        node.set_level(level.saturating_sub(1));
    });
}

/// Annotate an enclosing container `Ui` node (`InnerResponse::response`) with
/// a landmark role (`Role::Banner`, `Role::Main`, or `Role::Region`) and an
/// accessible label so screen readers group child controls inside it.
pub fn landmark(resp: &Response, role: Role, label: &str) {
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.set_role(role);
        if !label.is_empty() {
            node.set_label(label);
        }
        node.clear_value();
    });
}

/// Expose a custom-painted data row (`Role::Label`) by joining its non-empty
/// fields with `", "` so missing subtitles or sizes leave no dangling separators.
pub fn row_summary(resp: &Response, parts: &[&str]) {
    let mut text = String::new();
    for part in parts.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !text.is_empty() {
            text.push_str(", ");
        }
        text.push_str(part);
    }
    if !text.is_empty() {
        static_text(resp, &text);
    }
}

/// Expose a polite live status region (`Role::Status`, `Live::Polite`, atomic).
pub fn live_status(resp: &Response, text: &str) {
    live_region(resp, Role::Status, Live::Polite, text);
}

/// Expose an assertive live alert region (`Role::Alert`, `Live::Assertive`, atomic).
pub fn live_alert(resp: &Response, text: &str) {
    live_region(resp, Role::Alert, Live::Assertive, text);
}

fn live_region(resp: &Response, role: Role, live: Live, text: &str) {
    resp.widget_info(|| WidgetInfo::labeled(role, true, text));
    resp.ctx.accesskit_node_builder(resp.id, |node| {
        node.set_role(role);
        node.set_label(text);
        node.clear_value();
        node.set_live(live);
        node.set_live_atomic();
    });
}

/// Throttles high-frequency live-region updates so assistive technologies
/// receive phase transitions immediately and periodic milestones during
/// sustained progress loops instead of per-frame counter spam.
#[derive(Clone, Default)]
pub struct LiveThrottle {
    last_phase: Option<u8>,
    last_text: String,
    last_at: f64,
}

impl LiveThrottle {
    /// Returns the text that should be published to the live region at `now`
    /// (in seconds). Phase changes always pass through immediately; updates
    /// within the same phase are held until `min_interval_secs` has elapsed.
    pub fn announce(&mut self, phase: u8, text: &str, now: f64, min_interval_secs: f64) -> String {
        let phase_changed = self.last_phase != Some(phase);
        if self.last_text.is_empty() || phase_changed {
            self.last_phase = Some(phase);
            self.last_text.clear();
            self.last_text.push_str(text);
            self.last_at = now;
            return self.last_text.clone();
        }
        if text != self.last_text
            && (min_interval_secs <= 0.0 || now - self.last_at >= min_interval_secs)
        {
            self.last_text.clear();
            self.last_text.push_str(text);
            self.last_at = now;
        }
        self.last_text.clone()
    }
}

/// Expose a polite live status region whose text updates are throttled per
/// widget `Id` within the same `phase`.
pub fn live_status_throttled(resp: &Response, phase: u8, text: &str, min_interval_secs: f64) {
    live_region_throttled(
        resp,
        Role::Status,
        Live::Polite,
        phase,
        text,
        min_interval_secs,
    );
}

/// Expose an assertive live alert region whose text updates are throttled per
/// widget `Id` within the same `phase`.
pub fn live_alert_throttled(resp: &Response, phase: u8, text: &str, min_interval_secs: f64) {
    live_region_throttled(
        resp,
        Role::Alert,
        Live::Assertive,
        phase,
        text,
        min_interval_secs,
    );
}

fn live_region_throttled(
    resp: &Response,
    role: Role,
    live: Live,
    phase: u8,
    text: &str,
    min_interval_secs: f64,
) {
    let now = resp.ctx.input(|i| i.time);
    let key = resp.id.with("a11y_live_throttle");
    let announced = resp.ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<LiveThrottle>(key);
        state.announce(phase, text, now, min_interval_secs)
    });
    live_region(resp, role, live, &announced);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, RawInput, Rect, Sense, Vec2};

    fn run_a11y(
        ctx: &egui::Context,
        time: f64,
        draw: impl FnMut(&mut egui::Ui),
    ) -> egui::accesskit::TreeUpdate {
        ctx.enable_accesskit();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
            time: Some(time),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, draw);
        out.textures_delta.clear();
        out.platform_output
            .accesskit_update
            .expect("accesskit update must be produced when enabled")
    }

    fn find_node<'a>(
        update: &'a egui::accesskit::TreeUpdate,
        label: &str,
    ) -> &'a egui::accesskit::Node {
        update
            .nodes
            .iter()
            .find_map(|(_, n)| (n.label() == Some(label)).then_some(n))
            .unwrap_or_else(|| {
                let labels: Vec<_> = update
                    .nodes
                    .iter()
                    .filter_map(|(_, n)| n.label().map(|l| (n.role(), l)))
                    .collect();
                panic!("missing AccessKit node with label {label:?}; saw {labels:?}");
            })
    }

    #[test]
    fn helpers_emit_expected_roles_and_states() {
        let ctx = egui::Context::default();
        let update = run_a11y(&ctx, 0.0, |ui| {
            let (_, r_btn) = ui.allocate_exact_size(Vec2::new(80.0, 32.0), Sense::click());
            button(&r_btn, "Scan again", true, None);

            let (_, r_dis) = ui.allocate_exact_size(Vec2::new(80.0, 32.0), Sense::hover());
            button(
                &r_dis,
                "Clean now",
                false,
                Some("Available once the scan finishes."),
            );

            let (_, r_tog) = ui.allocate_exact_size(Vec2::new(80.0, 32.0), Sense::click());
            toggle_button(&r_tog, "C: 120 GB free", true);

            let r_lnk = ui.add(egui::Label::new("Show in Explorer").sense(Sense::click()));
            link(&r_lnk, "Show in Explorer");

            let (_, r_cb_on) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
            checkbox(&r_cb_on, "Select Thumbnails", Toggled::True, true);

            let (_, r_cb_mix) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
            checkbox(&r_cb_mix, "Select verified caches", Toggled::Mixed, true);

            let (_, r_disc) = ui.allocate_exact_size(Vec2::new(200.0, 40.0), Sense::click());
            disclosure(&r_disc, "Installed apps", true);

            let (_, r_status) = ui.allocate_exact_size(Vec2::new(200.0, 20.0), Sense::hover());
            live_status(&r_status, "Measuring as administrator…");

            let (_, r_alert) = ui.allocate_exact_size(Vec2::new(200.0, 20.0), Sense::hover());
            live_alert(&r_alert, "Can't be undone");

            let (_, r_text) = ui.allocate_exact_size(Vec2::new(200.0, 20.0), Sense::hover());
            static_text(&r_text, "Deleted for good: 200 MB");

            let (_, r_head) = ui.allocate_exact_size(Vec2::new(200.0, 32.0), Sense::hover());
            heading(
                &r_head,
                "App leftovers, Review before recycling. These start unchecked.",
                2,
            );

            let (_, r_row) = ui.allocate_exact_size(Vec2::new(200.0, 24.0), Sense::hover());
            row_summary(&r_row, &["DemoApp", "", "120 MB"]);

            let (_, r_row_uninstalled) =
                ui.allocate_exact_size(Vec2::new(200.0, 24.0), Sense::hover());
            row_summary(&r_row_uninstalled, &["OldApp", "Uninstalled", ""]);
        });

        let btn = find_node(&update, "Scan again");
        assert_eq!(btn.role(), Role::Button);
        assert!(!btn.is_disabled());
        assert_eq!(btn.description(), None);

        let dis = find_node(&update, "Clean now");
        assert_eq!(dis.role(), Role::Button);
        assert!(dis.is_disabled());
        assert_eq!(dis.description(), Some("Available once the scan finishes."));

        let tog = find_node(&update, "C: 120 GB free");
        assert_eq!(tog.role(), Role::Button);
        assert_eq!(tog.toggled(), Some(Toggled::True));

        let lnk = find_node(&update, "Show in Explorer");
        assert_eq!(lnk.role(), Role::Link);
        assert_eq!(lnk.value(), None);

        let cb_on = find_node(&update, "Select Thumbnails");
        assert_eq!(cb_on.role(), Role::CheckBox);
        assert_eq!(cb_on.toggled(), Some(Toggled::True));

        let cb_mix = find_node(&update, "Select verified caches");
        assert_eq!(cb_mix.role(), Role::CheckBox);
        assert_eq!(cb_mix.toggled(), Some(Toggled::Mixed));

        let disc = find_node(&update, "Installed apps");
        assert_eq!(disc.role(), Role::DisclosureTriangle);
        assert_eq!(disc.is_expanded(), Some(true));

        let status = find_node(&update, "Measuring as administrator…");
        assert_eq!(status.role(), Role::Status);
        assert_eq!(status.live(), Some(Live::Polite));
        assert!(status.is_live_atomic());

        let alert = find_node(&update, "Can't be undone");
        assert_eq!(alert.role(), Role::Alert);
        assert_eq!(alert.live(), Some(Live::Assertive));
        assert!(alert.is_live_atomic());

        let text = find_node(&update, "Deleted for good: 200 MB");
        assert_eq!(text.role(), Role::Label);
        assert_eq!(text.value(), None);

        let head = find_node(
            &update,
            "App leftovers, Review before recycling. These start unchecked.",
        );
        assert_eq!(head.role(), Role::Heading);
        assert_eq!(head.level(), Some(1));
        assert_eq!(head.value(), None);

        let row = find_node(&update, "DemoApp, 120 MB");
        assert_eq!(row.role(), Role::Label);
        assert_eq!(row.value(), None);

        let row_uninstalled = find_node(&update, "OldApp, Uninstalled");
        assert_eq!(row_uninstalled.role(), Role::Label);
        assert_eq!(row_uninstalled.value(), None);
    }

    #[test]
    fn live_throttle_holds_same_phase_and_passes_phase_changes() {
        let mut t = LiveThrottle::default();
        assert_eq!(
            t.announce(1, "Scanning C: · 100 files", 0.0, 3.0),
            "Scanning C: · 100 files"
        );
        assert_eq!(
            t.announce(1, "Scanning C: · 200 files", 0.5, 3.0),
            "Scanning C: · 100 files"
        );
        assert_eq!(
            t.announce(1, "Scanning C: · 500 files", 2.9, 3.0),
            "Scanning C: · 100 files"
        );
        assert_eq!(
            t.announce(1, "Scanning C: · 900 files", 3.0, 3.0),
            "Scanning C: · 900 files"
        );
        // Phase transition passes through immediately even within the 3.0s window.
        assert_eq!(
            t.announce(2, "C: · 1,200 files · 4 s", 3.2, 3.0),
            "C: · 1,200 files · 4 s"
        );
    }

    #[test]
    fn live_status_throttled_updates_accesskit_tree_by_phase_and_interval() {
        let ctx = egui::Context::default();
        let u0 = run_a11y(&ctx, 0.0, |ui| {
            let r = ui.interact(
                Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 20.0)),
                ui.scope_id().with("s"),
                Sense::hover(),
            );
            live_status_throttled(&r, 1, "Scanning C: · 10 files", 3.0);
        });
        assert_eq!(
            find_node(&u0, "Scanning C: · 10 files").live(),
            Some(Live::Polite)
        );

        // 1 second later in the same phase: held at previous text.
        let u1 = run_a11y(&ctx, 1.0, |ui| {
            let r = ui.interact(
                Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 20.0)),
                ui.scope_id().with("s"),
                Sense::hover(),
            );
            live_status_throttled(&r, 1, "Scanning C: · 500 files", 3.0);
        });
        assert_eq!(
            find_node(&u1, "Scanning C: · 10 files").role(),
            Role::Status
        );

        // 3.5 seconds later in the same phase: milestone published.
        let u2 = run_a11y(&ctx, 3.5, |ui| {
            let r = ui.interact(
                Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 20.0)),
                ui.scope_id().with("s"),
                Sense::hover(),
            );
            live_status_throttled(&r, 1, "Scanning C: · 2,000 files", 3.0);
        });
        assert_eq!(
            find_node(&u2, "Scanning C: · 2,000 files").role(),
            Role::Status
        );

        // Phase change at 3.8 seconds: published immediately.
        let u3 = run_a11y(&ctx, 3.8, |ui| {
            let r = ui.interact(
                Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 20.0)),
                ui.scope_id().with("s"),
                Sense::hover(),
            );
            live_status_throttled(&r, 2, "C: · 2,400 files · 4 s", 0.0);
        });
        assert_eq!(
            find_node(&u3, "C: · 2,400 files · 4 s").role(),
            Role::Status
        );
    }

    fn is_descendant(
        update: &egui::accesskit::TreeUpdate,
        ancestor: egui::accesskit::NodeId,
        target: egui::accesskit::NodeId,
    ) -> bool {
        let mut stack = vec![ancestor];
        while let Some(id) = stack.pop() {
            if let Some((_, node)) = update.nodes.iter().find(|(nid, _)| *nid == id) {
                for &child in node.children() {
                    if child == target {
                        return true;
                    }
                    stack.push(child);
                }
            }
        }
        false
    }

    fn find_node_with_id<'a>(
        update: &'a egui::accesskit::TreeUpdate,
        label: &str,
    ) -> (egui::accesskit::NodeId, &'a egui::accesskit::Node) {
        update
            .nodes
            .iter()
            .find_map(|(id, n)| (n.label() == Some(label)).then_some((*id, n)))
            .unwrap_or_else(|| {
                let labels: Vec<_> = update
                    .nodes
                    .iter()
                    .filter_map(|(_, n)| n.label().map(|l| (n.role(), l)))
                    .collect();
                panic!("missing AccessKit node with label {label:?}; saw {labels:?}");
            })
    }

    #[test]
    fn heading_emits_zero_based_levels_on_painted_and_label_nodes() {
        let ctx = egui::Context::default();
        let update = run_a11y(&ctx, 0.0, |ui| {
            let (_, r_h1) = ui.allocate_exact_size(Vec2::new(120.0, 24.0), Sense::hover());
            heading(&r_h1, "Mopper", 1);

            let r_h2 = ui.label("120 GB free");
            heading(&r_h2, "120 GB free", 2);

            let r_h3 = ui.label("Largest on C: · file sizes");
            heading(&r_h3, "Largest on C: · file sizes", 3);
        });

        let h1 = find_node(&update, "Mopper");
        assert_eq!(h1.role(), Role::Heading);
        assert_eq!(h1.level(), Some(0));
        assert_eq!(h1.value(), None);

        let h2 = find_node(&update, "120 GB free");
        assert_eq!(h2.role(), Role::Heading);
        assert_eq!(h2.level(), Some(1));
        assert_eq!(h2.value(), None);

        let h3 = find_node(&update, "Largest on C: · file sizes");
        assert_eq!(h3.role(), Role::Heading);
        assert_eq!(h3.level(), Some(2));
        assert_eq!(h3.value(), None);
    }

    #[test]
    fn landmarks_emit_roles_labels_and_parent_child_controls() {
        let ctx = egui::Context::default();
        let update = run_a11y(&ctx, 0.0, |ui| {
            egui::Panel::top("test-header").show(ui, |ui| {
                let banner_resp = ui.scope(|ui| {
                    let (_, r_btn) = ui.allocate_exact_size(Vec2::new(80.0, 24.0), Sense::click());
                    button(&r_btn, "Scan again", true, None);
                });
                landmark(&banner_resp.response, Role::Banner, "Header");
            });

            egui::CentralPanel::default().show(ui, |ui| {
                let summary_resp = ui.scope(|ui| {
                    let r_h2 = ui.label("120 GB free");
                    heading(&r_h2, "120 GB free", 2);
                });
                landmark(&summary_resp.response, Role::Region, "Drive summary");

                let main_resp = ui.scope(|ui| {
                    let (_, r_cb) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                    checkbox(&r_cb, "Select Thumbnails", Toggled::True, true);
                });
                landmark(&main_resp.response, Role::Main, "Cleanup checklist");

                let dock_resp = ui.scope(|ui| {
                    let (_, r_clean) =
                        ui.allocate_exact_size(Vec2::new(90.0, 32.0), Sense::click());
                    button(&r_clean, "Clean now", true, None);
                });
                landmark(&dock_resp.response, Role::Region, "Clean actions");
            });
        });

        let (banner_id, banner) = find_node_with_id(&update, "Header");
        assert_eq!(banner.role(), Role::Banner);
        let (scan_id, _) = find_node_with_id(&update, "Scan again");
        assert!(
            is_descendant(&update, banner_id, scan_id),
            "Header banner must parent Scan again button"
        );

        let (summary_id, summary) = find_node_with_id(&update, "Drive summary");
        assert_eq!(summary.role(), Role::Region);
        let (free_id, _) = find_node_with_id(&update, "120 GB free");
        assert!(
            is_descendant(&update, summary_id, free_id),
            "Drive summary region must parent free-space heading"
        );

        let (main_id, main) = find_node_with_id(&update, "Cleanup checklist");
        assert_eq!(main.role(), Role::Main);
        let (cb_id, _) = find_node_with_id(&update, "Select Thumbnails");
        assert!(
            is_descendant(&update, main_id, cb_id),
            "Cleanup checklist main landmark must parent checkbox"
        );

        let (dock_id, dock) = find_node_with_id(&update, "Clean actions");
        assert_eq!(dock.role(), Role::Region);
        let (clean_id, _) = find_node_with_id(&update, "Clean now");
        assert!(
            is_descendant(&update, dock_id, clean_id),
            "Clean actions region must parent Clean now button"
        );
    }

    #[test]
    fn describe_sets_description_preserves_existing_and_skips_duplicates() {
        let ctx = egui::Context::default();
        let mut label_id = egui::Id::NULL;
        let update = run_a11y(&ctx, 0.0, |ui| {
            let (_, r_pill) =
                ui.allocate_exact_size(Vec2::new(180.0, 22.0), Sense::focusable_noninteractive());
            static_text(&r_pill, "Cleans only when you confirm");
            describe(&r_pill, "Nothing is cleaned until you confirm.");

            let (_, r_empty) =
                ui.allocate_exact_size(Vec2::new(120.0, 22.0), Sense::focusable_noninteractive());
            static_text(&r_empty, "Empty description target");
            describe(&r_empty, "");

            let (_, r_existing) = ui.allocate_exact_size(Vec2::new(100.0, 32.0), Sense::hover());
            button(
                &r_existing,
                "Clean now",
                false,
                Some("Original disabled reason."),
            );
            describe(&r_existing, "Replacement tooltip text.");

            let (_, r_dup) =
                ui.allocate_exact_size(Vec2::new(160.0, 22.0), Sense::focusable_noninteractive());
            static_text(&r_dup, "Scanning C: · 400 files");
            describe(&r_dup, "Scanning C: · 400 files");

            let r_label = ui.add(
                egui::Label::new("Consequence summary").sense(Sense::focusable_noninteractive()),
            );
            label_id = r_label.id;
            describe(&r_label, "DirectX shader cache\n\nRebuilt automatically.");
        });

        let pill = find_node(&update, "Cleans only when you confirm");
        assert_eq!(pill.role(), Role::Label);
        assert_eq!(
            pill.description(),
            Some("Nothing is cleaned until you confirm.")
        );

        let empty = find_node(&update, "Empty description target");
        assert_eq!(empty.description(), None);

        let existing = find_node(&update, "Clean now");
        assert_eq!(existing.description(), Some("Original disabled reason."));

        let dup = find_node(&update, "Scanning C: · 400 files");
        assert_eq!(dup.description(), None);

        let (_, label) = update
            .nodes
            .iter()
            .find(|(id, _)| *id == label_id.accesskit_id())
            .expect("egui::Label node must appear in AccessKit tree");
        assert_eq!(label.role(), Role::Label);
        assert_eq!(
            label.label().or_else(|| label.value()),
            Some("Consequence summary")
        );
        assert_eq!(
            label.description(),
            Some("DirectX shader cache\n\nRebuilt automatically.")
        );
    }

    #[test]
    fn text_input_sets_label_while_preserving_role_and_value() {
        let ctx = egui::Context::default();
        let mut empty_text = String::new();
        let mut filled_text = String::from("cache");
        let mut empty_id = egui::Id::NULL;
        let mut filled_id = egui::Id::NULL;
        let mut status_id = egui::Id::NULL;

        let update = run_a11y(&ctx, 0.0, |ui| {
            let r_empty = ui.add(
                egui::TextEdit::singleline(&mut empty_text)
                    .id_salt("empty_search")
                    .hint_text("Search folders…"),
            );
            text_input(&r_empty, "Search folders");
            empty_id = r_empty.id;

            let r_filled = ui.add(
                egui::TextEdit::singleline(&mut filled_text)
                    .id_salt("filled_search")
                    .hint_text("Filter subfolders…"),
            );
            text_input(&r_filled, "Filter subfolders");
            filled_id = r_filled.id;

            let r_status = ui.label("2 folders");
            live_status_throttled(&r_status, 1, "2 folders", 0.75);
            status_id = r_status.id;
        });

        let (_, empty_node) = update
            .nodes
            .iter()
            .find(|(id, _)| *id == empty_id.accesskit_id())
            .expect("empty TextEdit node must appear in AccessKit tree");
        assert_eq!(empty_node.role(), Role::TextInput);
        assert_eq!(empty_node.label(), Some("Search folders"));
        assert_eq!(empty_node.value().unwrap_or(""), "");

        let (_, filled_node) = update
            .nodes
            .iter()
            .find(|(id, _)| *id == filled_id.accesskit_id())
            .expect("filled TextEdit node must appear in AccessKit tree");
        assert_eq!(filled_node.role(), Role::TextInput);
        assert_eq!(filled_node.label(), Some("Filter subfolders"));
        assert_eq!(filled_node.value(), Some("cache"));

        let (_, status_node) = update
            .nodes
            .iter()
            .find(|(id, _)| *id == status_id.accesskit_id())
            .expect("live status label node must appear in AccessKit tree");
        assert_eq!(status_node.role(), Role::Status);
        assert_eq!(status_node.label(), Some("2 folders"));
        assert_eq!(status_node.value(), None);
        assert_eq!(status_node.live(), Some(Live::Polite));
        assert!(status_node.is_live_atomic());
    }

    #[test]
    fn context_menu_trigger_sets_popup_metadata_and_preserves_existing_description() {
        let ctx = egui::Context::default();
        let update = run_a11y(&ctx, 0.0, |ui| {
            let (_, r_plain) =
                ui.allocate_exact_size(Vec2::new(160.0, 24.0), Sense::focusable_noninteractive());
            static_text(&r_plain, "pagefile.sys, 8 GB");
            context_menu_trigger(&r_plain, "Press Shift+F10 or Menu for actions");

            let (_, r_btn) = ui.allocate_exact_size(Vec2::new(160.0, 24.0), Sense::click());
            button(
                &r_btn,
                "Downloads, 10 GB",
                true,
                Some("Open folder in inspector"),
            );
            context_menu_trigger(&r_btn, "Press Shift+F10 or Menu for actions");
        });

        let plain = find_node(&update, "pagefile.sys, 8 GB");
        assert_eq!(plain.has_popup(), Some(egui::accesskit::HasPopup::Menu));
        assert!(plain.supports_action(egui::accesskit::Action::ShowContextMenu));
        assert_eq!(
            plain.description(),
            Some("Press Shift+F10 or Menu for actions")
        );

        let btn = find_node(&update, "Downloads, 10 GB");
        assert_eq!(btn.has_popup(), Some(egui::accesskit::HasPopup::Menu));
        assert!(btn.supports_action(egui::accesskit::Action::ShowContextMenu));
        assert_eq!(btn.description(), Some("Open folder in inspector"));
    }
}
