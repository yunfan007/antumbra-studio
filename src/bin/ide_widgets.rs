//! IDE 通用小部件（A4 拆分）。
#![allow(dead_code)]

use super::*;

pub(crate) fn info_chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::NONE
        .fill(color.gamma_multiply(0.14))
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.35)))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(color).size(9.0));
        });
}

pub(crate) fn internal_badge(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(Color32::from_rgb(156, 38, 46))
        .corner_radius(egui::CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(7, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .color(Color32::from_rgb(255, 238, 238))
                    .strong()
                    .size(9.5),
            );
        });
}

pub(crate) fn inspector_kv(ui: &mut egui::Ui, key: &str, value: String, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).color(pal().muted).size(9.5));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).color(color).strong().size(9.5));
        });
    });
}

pub(crate) fn play_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(68.0, 24.0), egui::Sense::click());
    let fill = if response.hovered() {
        Color32::from_rgb(244, 194, 118)
    } else {
        pal().accent
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(5), fill);
    let center = rect.left_center() + egui::vec2(13.0, 0.0);
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            center + egui::vec2(-4.5, -5.0),
            center + egui::vec2(-4.5, 5.0),
            center + egui::vec2(5.0, 0.0),
        ],
        pal().on_accent,
        egui::Stroke::NONE,
    ));
    ui.painter().text(
        egui::pos2(rect.left() + 24.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(12.5),
        pal().on_accent,
    );
    response
        .on_hover_text("F5")
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .color(pal().accent)
            .strong()
            .size(11.5),
    );
}

pub(crate) fn menu_row(ui: &mut egui::Ui, label: &str, shortcut: &str) -> bool {
    let width = 214.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 21.0), egui::Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, 0, pal().accent_dim);
    }
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(12.0),
        if response.hovered() {
            pal().selection_text
        } else {
            pal().text
        },
    );
    if !shortcut.is_empty() {
        ui.painter().text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            Align2::RIGHT_CENTER,
            shortcut,
            FontId::proportional(10.5),
            pal().muted,
        );
    }
    let clicked = response.clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// 置灰的菜单行：字是灰的、点了没反应，悬停说明为什么不能用。
/// VS 里不适用当前工程的命令也是这个形态，比“点了再弹一句不支持”干净。
pub(crate) fn menu_row_off(ui: &mut egui::Ui, label: &str, shortcut: &str, reason: &str) {
    let width = 214.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 21.0), egui::Sense::hover());
    let dim = pal().muted.gamma_multiply(0.75);
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(12.0),
        dim,
    );
    if !shortcut.is_empty() {
        ui.painter().text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            Align2::RIGHT_CENTER,
            shortcut,
            FontId::proportional(10.5),
            dim,
        );
    }
    response.on_hover_text(reason);
}

pub(crate) fn file_row(ui: &mut egui::Ui, path: &Path, label: &str, selected: bool, tooltip: &str) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let height = 22.0;
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    if selected {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(4), pal().accent_dim);
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 2.0, rect.top() + 4.0),
            egui::vec2(2.0, height - 8.0),
        );
        ui.painter()
            .rect_filled(bar, egui::CornerRadius::same(1), pal().accent);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(4), pal().hover);
    }
    let icon_color = if selected {
        pal().selection_text
    } else if ext == "pnbi" {
        pal().ty
    } else if ext == "pnbform" || ext == "viproj" {
        pal().green
    } else {
        pal().keyword
    };
    ui.painter().circle_filled(
        egui::pos2(rect.left() + 11.0, rect.center().y),
        2.8,
        icon_color,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 21.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(11.0),
        if selected {
            pal().selection_text
        } else {
            pal().text
        },
    );
    response
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

pub(crate) fn render_nodes(
    ui: &mut egui::Ui,
    nodes: &[FsNode],
    root: &Path,
    active: Option<&Path>,
    clicked: &mut Option<PathBuf>,
) {
    for node in nodes {
        match node {
            FsNode::Dir(name, children) => {
                egui::CollapsingHeader::new(RichText::new(name).color(pal().text).size(11.0))
                    .id_salt(("dir", name))
                    .default_open(true)
                    .show(ui, |ui| {
                        render_nodes(ui, children, root, active, clicked);
                    });
            }
            FsNode::File(path, name) => {
                let selected = active.map(|p| p == path).unwrap_or(false);
                if file_row(ui, path, name, selected, &rel_path(root, path)) {
                    *clicked = Some(path.clone());
                }
            }
        }
    }
}
