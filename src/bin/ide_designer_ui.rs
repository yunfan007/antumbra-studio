//! 窗口设计器的画布与面板（从 antumbra.rs 拆出的模块，A4）。
//!
//! 文件只有一个入口 `designer_ui`，其余都是它内部的闭包，按顺序分四段：
//! 1. **顶部工具条**：控件工具箱、对齐、缩放、撤销/重做、预览与代码；
//! 2. **画布**：按 `view.zoom`（夹在 0.35–4.0）画窗体与控件，处理选中、拖动、
//!    八向缩放、网格吸附与对齐参考线；
//! 3. **右侧属性/事件页**：属性改值、事件绑定到处理函数；
//! 4. **底部状态栏**：坐标、控件数、缩放比例。
//!
//! 两条约定：
//! - 撤销栈与重做栈存在 egui 的临时数据里（键按窗体标题区分），
//!   这样同一个设计器被多次打开也不会串历史；
//! - 焦点在属性输入框里时不抢 Ctrl+Z / Ctrl+Y，让 egui 自己撤销文字。
#![allow(dead_code)]

use super::*;

pub(crate) fn designer_ui(ui: &mut egui::Ui, form: &mut DesignerForm) -> DesignerAction {
    let mut action = DesignerAction::default();
    let state_id = ui.scope_id().with(("designer_view", form.title.clone()));
    let mut view = ui
        .data(|data| data.get_temp::<DesignerViewState>(state_id))
        .unwrap_or_default();
    view.zoom = view.zoom.clamp(0.35, 4.0);

    // 撤销/重做深度：和 antumbra 的 DesignerHistory 共用同一个临时数据键。
    let history_id = egui::Id::unique(("designer_history", form.title.clone()));
    let (undo_depth, redo_depth) = ui.data(|d| {
        d.get_temp::<DesignerHistory>(history_id)
            .map(|h| (h.undo.len(), h.redo.len()))
            .unwrap_or((0, 0))
    });

    // 快捷键：焦点在属性输入框里时不抢 Ctrl+Z，让 egui 自己撤销文字。
    if ui.memory(|m| m.focused().is_none()) {
        let (undo_key, redo_key) = ui.input_mut(|i| {
            let undo = i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z);
            let redo = i.consume_key(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::Z,
            ) || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Y);
            (undo, redo)
        });
        if undo_key {
            action.undo = true;
        }
        if redo_key {
            action.redo = true;
        }
    }

    egui::Frame::NONE
        .fill(pal().panel)
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (mark_rect, _) =
                    ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
                ui.painter().rect_filled(mark_rect, 4, pal().accent);
                ui.painter().text(
                    mark_rect.center(),
                    Align2::CENTER_CENTER,
                    "W",
                    FontId::proportional(12.0),
                    pal().on_accent,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("窗口设计器")
                            .color(pal().text)
                            .strong()
                            .size(13.5),
                    );
                    ui.label(
                        RichText::new("WinForms Designer · 实时布局")
                            .color(pal().muted)
                            .size(9.0),
                    );
                });
                ui.add_space(10.0);
                designer_status_chip(ui, &form.title);
                designer_status_chip(ui, &format!("{} × {}", form.width, form.height));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("生成代码").color(pal().status_text).size(10.5),
                            )
                            .fill(pal().accent),
                        )
                        .on_hover_text("生成 <窗体名>.generated.pnb")
                        .clicked()
                    {
                        action.generate = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(RichText::new("保存窗体").size(10.5))
                                .fill(pal().panel_alt),
                        )
                        .clicked()
                    {
                        action.save = true;
                    }
                    ui.add_enabled_ui(redo_depth > 0, |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("重做").size(10.5))
                                    .fill(pal().panel_alt),
                            )
                            .on_hover_text("Ctrl+Shift+Z / Ctrl+Y")
                            .clicked()
                        {
                            action.redo = true;
                        }
                    });
                    ui.add_enabled_ui(undo_depth > 0, |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("撤销").size(10.5))
                                    .fill(pal().panel_alt),
                            )
                            .on_hover_text("Ctrl+Z")
                            .clicked()
                        {
                            action.undo = true;
                        }
                    });
                });
            });
        });

    egui::Frame::NONE
        .fill(pal().bg)
        .inner_margin(egui::Margin::symmetric(10, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(view.show_grid, RichText::new("对齐网格").size(9.5))
                    .on_hover_text("显示 WinForms 设计器的点阵网格")
                    .clicked()
                {
                    view.show_grid = !view.show_grid;
                }
                ui.label(
                    RichText::new("吸附 4 px")
                        .color(pal().muted)
                        .size(9.0),
                );
                ui.separator();
                if ui.small_button("−").on_hover_text("缩小").clicked() {
                    view.zoom = (view.zoom - 0.1).clamp(0.35, 4.0);
                }
                ui.label(
                    RichText::new(format!("{:>3}%", (view.zoom * 100.0).round() as i32))
                        .color(pal().text)
                        .monospace()
                        .size(9.5),
                );
                if ui.small_button("+").on_hover_text("放大").clicked() {
                    view.zoom = (view.zoom + 0.1).clamp(0.35, 4.0);
                }
                if ui
                    .small_button("适应")
                    .on_hover_text("恢复为适应窗口的缩放")
                    .clicked()
                {
                    view.zoom = 1.0;
                }
                ui.separator();
                if ui
                    .small_button("前移")
                    .on_hover_text("将选中控件向顶层移动一层")
                    .clicked()
                {
                    if let Some(index) = form.selected {
                        if index + 1 < form.controls.len() {
                            form.controls.swap(index, index + 1);
                            form.selected = Some(index + 1);
                            action.changed = true;
                        }
                    }
                }
                if ui
                    .small_button("后移")
                    .on_hover_text("将选中控件向底层移动一层")
                    .clicked()
                {
                    if let Some(index) = form.selected {
                        if index > 0 {
                            form.controls.swap(index, index - 1);
                            form.selected = Some(index - 1);
                            action.changed = true;
                        }
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} 个控件 · {}",
                            form.controls.len(),
                            form.title
                        ))
                        .color(pal().muted)
                        .size(9.0),
                    );
                });
            });
        });

    let full_height = ui.available_height().max(300.0);
    ui.horizontal_top(|ui| {
        designer_toolbox(ui, form, &mut view, &mut action, 210.0, full_height);
        ui.separator();
        let right_width = 292.0;
        let canvas_width = (ui.available_width() - right_width - 10.0).max(240.0);
        designer_canvas(ui, form, &mut action, &view, canvas_width, full_height);
        ui.separator();
        designer_inspector(ui, form, &mut view, &mut action, right_width, full_height);
    });

    ui.data_mut(|data| data.insert_temp(state_id, view));
    action
}

pub(crate) fn start_template_card(ui: &mut egui::Ui, width: f32, title: &str, hint: &str) -> bool {
    let frame = egui::Frame::NONE
        .fill(pal().panel)
        .corner_radius(egui::CornerRadius::same(0))
        .inner_margin(egui::Margin::symmetric(12, 9));
    let response = frame
        .show(ui, |ui| {
            ui.set_width((width - 26.0).max(120.0));
            ui.label(
                RichText::new(title)
                    .color(pal().text)
                    .strong()
                    .size(12.0),
            );
            ui.label(RichText::new(hint).color(pal().muted).size(9.5));
        })
        .response
        .interact(egui::Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

pub(crate) fn designer_status_chip(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(pal().panel_alt)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(pal().muted).size(9.5));
        });
}

pub(crate) fn designer_toolbox(
    ui: &mut egui::Ui,
    form: &mut DesignerForm,
    view: &mut DesignerViewState,
    action: &mut DesignerAction,
    width: f32,
    height: f32,
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        Layout::top_down(Align::LEFT),
        |ui| {
            egui::Frame::NONE
                .fill(pal().panel)
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("工具箱")
                                .color(pal().text)
                                .strong()
                                .size(11.5),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{}", WidgetKind::ALL.len()))
                                    .color(pal().accent)
                                    .monospace()
                                    .size(9.0),
                            );
                        });
                    });
                    ui.add_space(3.0);
                    let search = ui.add(
                        TextEdit::singleline(&mut view.filter)
                            .hint_text("搜索控件…")
                            .desired_width(f32::INFINITY)
                            .font(FontId::proportional(10.0)),
                    );
                    let _ = text_edit_context_menu(ui.ctx(), &search, &mut view.filter);
                    ui.add_space(4.0);

                    let filter = view.filter.trim().to_lowercase();
                    let available = ui.available_height().max(40.0);
                    ScrollArea::vertical()
                        .id_salt("designer_toolbox")
                        .max_height(available)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut shown = 0usize;
                            for category in ["常用控件", "容器", "其他控件"] {
                                let kinds: Vec<WidgetKind> = WidgetKind::ALL
                                    .iter()
                                    .copied()
                                    .filter(|kind| kind.category() == category)
                                    .filter(|kind| {
                                        filter.is_empty()
                                            || kind.english_label().to_lowercase().contains(&filter)
                                            || kind.chinese_label().contains(&filter)
                                            || kind.label().to_lowercase().contains(&filter)
                                    })
                                    .collect();
                                if kinds.is_empty() {
                                    continue;
                                }
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(category)
                                        .color(pal().muted)
                                        .strong()
                                        .size(8.5),
                                );
                                ui.add_space(2.0);
                                for kind in kinds {
                                    shown += 1;
                                    if designer_toolbox_item(ui, kind, width - 24.0) {
                                        form.add_control(kind);
                                        action.changed = true;
                                    }
                                }
                            }
                            if shown == 0 {
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("没有匹配的控件")
                                        .color(pal().muted)
                                        .size(9.5),
                                );
                            }
                            ui.add_space(8.0);
                            ui.separator();
                            ui.label(
                                RichText::new("单击添加；画布内拖动移动，蓝色控制点调整尺寸。")
                                    .color(pal().muted)
                                    .size(8.5),
                            );
                        });
                });
        },
    );
}

pub(crate) fn designer_toolbox_item(ui: &mut egui::Ui, kind: WidgetKind, width: f32) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, 30.0),
        egui::Sense::click_and_drag(),
    );
    let hovered = response.hovered();
    let painter = ui.painter();
    if hovered {
        painter.rect_filled(rect, 3, pal().hover);
    }
    let icon_rect = egui::Rect::from_min_size(
        rect.left_center() + egui::vec2(5.0, -9.0),
        egui::vec2(18.0, 18.0),
    );
    draw_widget_glyph(painter, icon_rect, kind);
    painter.text(
        rect.left_top() + egui::vec2(29.0, 4.0),
        Align2::LEFT_TOP,
        kind.english_label(),
        FontId::proportional(10.0),
        if hovered { pal().accent } else { pal().text },
    );
    painter.text(
        rect.left_bottom() + egui::vec2(29.0, -4.0),
        Align2::LEFT_BOTTOM,
        kind.chinese_label(),
        FontId::proportional(8.0),
        pal().muted,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.drag_started() {
        response.dnd_set_drag_payload(kind);
    }
    let clicked = response.clicked();
    response.on_hover_text(format!(
        "{}：{} × {}；拖到画布可直接放置",
        kind.label(),
        kind.default_size().0,
        kind.default_size().1
    ));
    clicked
}

pub(crate) fn designer_canvas(
    ui: &mut egui::Ui,
    form: &mut DesignerForm,
    action: &mut DesignerAction,
    view: &DesignerViewState,
    width: f32,
    height: f32,
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        Layout::top_down(Align::LEFT),
        |ui| {
            let available_w = ui.available_width().max(240.0);
            let available_h = ui.available_height().max(200.0);
            let fit = ((available_w - 56.0) / form.width.max(200) as f32)
                .min((available_h - 96.0) / form.height.max(160) as f32)
                .clamp(0.40, 1.25);
            let scale = (fit * view.zoom).clamp(0.25, 2.5);
            let pad = 26.0;
            let title_h = (26.0 * scale).clamp(20.0, 28.0);
            let tray_h = 34.0;
            let client_size = egui::vec2(form.width as f32 * scale, form.height as f32 * scale);

            ScrollArea::both()
                .id_salt(("designer_canvas", form.title.clone()))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let total = egui::vec2(
                        client_size.x + pad * 2.0,
                        client_size.y + title_h + tray_h + pad * 2.0 + 10.0,
                    );
                    let (outer_rect, _) = ui.allocate_exact_size(total, egui::Sense::hover());
                    let frame_rect =
                        egui::Rect::from_min_size(outer_rect.min + egui::vec2(pad, pad), client_size + egui::vec2(0.0, title_h));
                    let client_rect = egui::Rect::from_min_size(
                        frame_rect.min + egui::vec2(0.0, title_h),
                        client_size,
                    );
                    let title_rect = egui::Rect::from_min_max(
                        frame_rect.min,
                        egui::pos2(frame_rect.max.x, frame_rect.min.y + title_h),
                    );
                    let tray_rect = egui::Rect::from_min_size(
                        egui::pos2(frame_rect.min.x, frame_rect.max.y + 10.0),
                        egui::vec2(client_size.x, tray_h),
                    );

                    let painter = ui.painter().clone();
                    painter.rect_filled(
                        frame_rect.translate(egui::vec2(5.0, 7.0)).expand(1.0),
                        4,
                        Color32::from_rgba_unmultiplied(0, 0, 0, 44),
                    );
                    painter.rect_filled(frame_rect, 3, Color32::from_rgb(246, 247, 249));
                    painter.rect_stroke(
                        frame_rect,
                        3,
                        egui::Stroke::new(1.0, Color32::from_rgb(150, 158, 168)),
                        egui::StrokeKind::Inside,
                    );
                    painter.rect_filled(title_rect, 0, Color32::from_rgb(250, 251, 252));
                    painter.line_segment(
                        [
                            egui::pos2(title_rect.min.x, title_rect.max.y),
                            egui::pos2(title_rect.max.x, title_rect.max.y),
                        ],
                        egui::Stroke::new(1.0, Color32::from_rgb(214, 219, 225)),
                    );
                    let form_icon = egui::Rect::from_min_size(
                        title_rect.left_center() + egui::vec2(8.0, -7.0),
                        egui::vec2(14.0, 14.0),
                    );
                    painter.rect_filled(form_icon, 2, pal().accent);
                    painter.text(
                        form_icon.center(),
                        Align2::CENTER_CENTER,
                        "F",
                        FontId::proportional(8.0),
                        pal().on_accent,
                    );
                    painter.text(
                        title_rect.left_center() + egui::vec2(28.0, 0.0),
                        Align2::LEFT_CENTER,
                        &form.title,
                        FontId::proportional((10.5 * scale).clamp(9.0, 12.0)),
                        Color32::from_rgb(32, 38, 46),
                    );
                    let button_y = title_rect.center().y;
                    for (offset, kind) in [(-40.0, 0u8), (-24.0, 1), (-8.0, 2)] {
                        let center = egui::pos2(title_rect.max.x + offset, button_y);
                        painter.circle_stroke(
                            center,
                            5.0,
                            egui::Stroke::new(1.0, Color32::from_rgb(160, 168, 178)),
                        );
                        match kind {
                            0 => {
                                painter.line_segment(
                                    [
                                        center - egui::vec2(3.0, 0.0),
                                        center + egui::vec2(3.0, 0.0),
                                    ],
                                    egui::Stroke::new(1.0, Color32::from_rgb(100, 108, 118)),
                                );
                            }
                            1 => {
                                painter.rect_stroke(
                                    egui::Rect::from_center_size(
                                        center,
                                        egui::vec2(7.0, 7.0),
                                    ),
                                    0,
                                    egui::Stroke::new(
                                        1.0,
                                        Color32::from_rgb(100, 108, 118),
                                    ),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            _ => {
                                painter.line_segment(
                                    [
                                        center - egui::vec2(2.5, 2.5),
                                        center + egui::vec2(2.5, 2.5),
                                    ],
                                    egui::Stroke::new(1.0, Color32::from_rgb(160, 80, 80)),
                                );
                                painter.line_segment(
                                    [
                                        center + egui::vec2(2.5, -2.5),
                                        center - egui::vec2(2.5, -2.5),
                                    ],
                                    egui::Stroke::new(1.0, Color32::from_rgb(160, 80, 80)),
                                );
                            }
                        }
                    }

                    painter.rect_filled(client_rect, 0, match form.theme.as_str() {
                        "Slate" => Color32::from_rgb(237, 239, 242),
                        "Paper" => Color32::from_rgb(250, 247, 240),
                        _ => Color32::from_rgb(247, 248, 250),
                    });
                    let ruler = 16.0;
                    let design_rect = egui::Rect::from_min_max(
                        client_rect.min + egui::vec2(ruler, ruler),
                        client_rect.max,
                    );
                    let top_ruler = egui::Rect::from_min_max(
                        client_rect.min,
                        egui::pos2(client_rect.max.x, client_rect.min.y + ruler),
                    );
                    let left_ruler = egui::Rect::from_min_max(
                        client_rect.min,
                        egui::pos2(client_rect.min.x + ruler, client_rect.max.y),
                    );
                    painter.rect_filled(top_ruler, 0, Color32::from_rgb(244, 245, 247));
                    painter.rect_filled(left_ruler, 0, Color32::from_rgb(244, 245, 247));
                    painter.line_segment(
                        [
                            egui::pos2(design_rect.min.x, top_ruler.min.y),
                            egui::pos2(design_rect.min.x, top_ruler.max.y),
                        ],
                        egui::Stroke::new(1.0, Color32::from_rgb(200, 206, 214)),
                    );
                    painter.line_segment(
                        [
                            egui::pos2(top_ruler.min.x, design_rect.min.y),
                            egui::pos2(top_ruler.max.x, design_rect.min.y),
                        ],
                        egui::Stroke::new(1.0, Color32::from_rgb(200, 206, 214)),
                    );
                    let ruler_font = FontId::monospace(7.0);
                    let ruler_ink = Color32::from_rgb(110, 118, 128);
                    let mut tick = 0i32;
                    while tick <= form.width.min(4096) {
                        let x = design_rect.min.x + tick as f32 * scale;
                        let major = tick % 64 == 0;
                        painter.line_segment(
                            [
                                egui::pos2(x, top_ruler.max.y - if major { 7.0 } else { 4.0 }),
                                egui::pos2(x, top_ruler.max.y),
                            ],
                            egui::Stroke::new(0.6, if major { ruler_ink } else { Color32::from_rgb(186, 192, 200) }),
                        );
                        if major {
                            painter.text(
                                egui::pos2(x + 2.0, top_ruler.min.y + 1.0),
                                Align2::LEFT_TOP,
                                tick.to_string(),
                                ruler_font.clone(),
                                ruler_ink,
                            );
                        }
                        tick += 16;
                    }
                    let mut tick = 0i32;
                    while tick <= form.height.min(4096) {
                        let y = design_rect.min.y + tick as f32 * scale;
                        let major = tick % 64 == 0;
                        painter.line_segment(
                            [
                                egui::pos2(left_ruler.max.x - if major { 7.0 } else { 4.0 }, y),
                                egui::pos2(left_ruler.max.x, y),
                            ],
                            egui::Stroke::new(0.6, if major { ruler_ink } else { Color32::from_rgb(186, 192, 200) }),
                        );
                        if major {
                            painter.text(
                                egui::pos2(left_ruler.min.x + 2.0, y + 1.0),
                                Align2::LEFT_TOP,
                                tick.to_string(),
                                ruler_font.clone(),
                                ruler_ink,
                            );
                        }
                        tick += 16;
                    }

                    let clipped = painter.with_clip_rect(design_rect);
                    if view.show_grid && scale >= 0.45 {
                        let step = 16.0 * scale;
                        let mut x = design_rect.min.x;
                        while x <= design_rect.max.x {
                            let mut y = design_rect.min.y;
                            while y <= design_rect.max.y {
                                clipped.circle_filled(
                                    egui::pos2(x, y),
                                    0.6,
                                    Color32::from_rgba_unmultiplied(120, 130, 142, 55),
                                );
                                y += step;
                            }
                            x += step;
                        }
                    }

                    let form_response = ui.interact(
                        design_rect,
                        ui.scope_id().with("designer_surface"),
                        egui::Sense::click(),
                    );
                    let canvas_hovered = ui
                        .input(|i| i.pointer.hover_pos())
                        .is_some_and(|pos| design_rect.contains(pos));
                    if canvas_hovered
                        && ui.ctx().memory(|memory| memory.focused().is_none())
                    {                        if ui.input_mut(|i| {
                            i.consume_key(egui::Modifiers::NONE, egui::Key::Delete)
                        }) {
                            if let Some(index) = form.selected {
                                form.remove_control(index);
                                action.changed = true;
                            }
                        }
                        if ui.input_mut(|i| {
                            i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                        }) {
                            form.selected = None;
                        }
                        if let Some(index) = form.selected.filter(|i| *i < form.controls.len()) {
                            let mut dx = 0i32;
                            let mut dy = 0i32;
                            if ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft)
                            }) {
                                dx -= 4;
                            }
                            if ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)
                            }) {
                                dx += 4;
                            }
                            if ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
                            }) {
                                dy -= 4;
                            }
                            if ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
                            }) {
                                dy += 4;
                            }
                            if dx != 0 || dy != 0 {
                                let c = &mut form.controls[index];
                                c.x = (c.x + dx).clamp(0, form.width.saturating_sub(c.width));
                                c.y = (c.y + dy).clamp(0, form.height.saturating_sub(c.height));
                                action.changed = true;
                            }
                        }
                    }
                    if let Some(dropped) = form_response.dnd_release_payload::<WidgetKind>() {
                        let pointer = ui
                            .input(|i| i.pointer.interact_pos())
                            .unwrap_or(design_rect.center());
                        let local = (pointer - design_rect.min) / scale;
                        let index = form.add_control(*dropped);
                        let (width, height) = form.controls[index].kind.default_size();
                        let form_width = form.width;
                        let form_height = form.height;
                        let c = &mut form.controls[index];
                        c.x = (((local.x - width as f32 / 2.0) / 4.0).round() as i32 * 4)
                            .clamp(0, form_width.saturating_sub(c.width));
                        c.y = (((local.y - height as f32 / 2.0) / 4.0).round() as i32 * 4)
                            .clamp(0, form_height.saturating_sub(c.height));
                        form.selected = Some(index);
                        action.changed = true;
                    }
                    let mut hit_control = false;
                    let mut vertical_guides: Vec<f32> = Vec::new();
                    let mut horizontal_guides: Vec<f32> = Vec::new();

                    for i in 0..form.controls.len() {
                        let selected = form.selected == Some(i);
                        let rect = designer_control_rect(&form.controls[i], design_rect, scale);
                        let drag_rect = if selected
                            && rect.width() > 22.0
                            && rect.height() > 22.0
                        {
                            rect.shrink(5.0)
                        } else {
                            rect
                        };
                        let response = ui.interact(
                            drag_rect,
                            ui.scope_id().with(("designer_control", form.controls[i].id)),
                            egui::Sense::click_and_drag(),
                        );
                        if response.clicked() {
                            form.selected = Some(i);
                            hit_control = true;
                        }
                        if response.double_clicked() {
                            form.selected = Some(i);
                            hit_control = true;
                            if let Some(event) = form.controls[i].kind.events().first() {
                                if form.handler(form.controls[i].id, event).is_none() {
                                    let name = form.default_handler(form.controls[i].id, event);
                                    form.set_handler(form.controls[i].id, event, name);
                                    action.changed = true;
                                }
                            }
                        }
                        if response.dragged() {
                            let delta = ui.input(|i| i.pointer.delta()) / scale;
                            let c = &form.controls[i];
                            let proposed_x =
                                ((c.x as f32 + delta.x) / 4.0).round() as i32 * 4;
                            let proposed_y =
                                ((c.y as f32 + delta.y) / 4.0).round() as i32 * 4;
                            let (sx, sy, guides_v, guides_h) = snap_control_position(
                                form,
                                i,
                                proposed_x,
                                proposed_y,
                                c.width,
                                c.height,
                            );
                            let c = &mut form.controls[i];
                            c.x = sx.clamp(0, form.width.saturating_sub(c.width));
                            c.y = sy.clamp(0, form.height.saturating_sub(c.height));
                            form.selected = Some(i);
                            vertical_guides = guides_v;
                            horizontal_guides = guides_h;
                            hit_control = true;
                            action.changed = true;
                        }

                        draw_designer_control(&clipped, rect, &form.controls[i], selected, scale, &form.theme);
                        if selected {
                            draw_designer_selection(&painter, rect);
                            for (handle, center) in designer_handle_positions(rect) {
                                let handle_rect = egui::Rect::from_center_size(
                                    center,
                                    egui::vec2(8.0, 8.0),
                                );
                                let handle_response = ui.interact(
                                    handle_rect,
                                    ui.scope_id().with((
                                        "designer_resize",
                                        form.controls[i].id,
                                        handle as u8,
                                    )),
                                    egui::Sense::drag(),
                                );
                                if handle_response.hovered() {
                                    ui.ctx().set_cursor_icon(handle.cursor());
                                }
                                if handle_response.dragged() {
                                    let delta = ui.input(|i| i.pointer.delta()) / scale;
                                    apply_control_resize(
                                        &mut form.controls[i],
                                        handle,
                                        delta,
                                        form.width,
                                        form.height,
                                    );
                                    action.changed = true;
                                    hit_control = true;
                                }
                                draw_designer_handle(&painter, handle_rect);
                            }
                        }
                    }

                    if form.selected.is_none() {
                        painter.rect_stroke(
                            design_rect,
                            0,
                            egui::Stroke::new(1.5, Color32::from_rgb(0, 120, 212)),
                            egui::StrokeKind::Inside,
                        );
                        painter.text(
                            design_rect.left_top() + egui::vec2(5.0, 4.0),
                            Align2::LEFT_TOP,
                            &form.title,
                            FontId::proportional(9.0),
                             Color32::from_rgb(0, 104, 184),
                        );
                    }

                    for x in vertical_guides {
                        let sx = design_rect.min.x + x * scale;
                        clipped.line_segment(
                            [
                                egui::pos2(sx, design_rect.min.y),
                                egui::pos2(sx, design_rect.max.y),
                            ],
                            egui::Stroke::new(1.0, Color32::from_rgb(0, 120, 212)),
                        );
                    }
                    for y in horizontal_guides {
                        let sy = design_rect.min.y + y * scale;
                        clipped.line_segment(
                            [
                                egui::pos2(design_rect.min.x, sy),
                                egui::pos2(design_rect.max.x, sy),
                            ],
                            egui::Stroke::new(1.0, Color32::from_rgb(0, 120, 212)),
                        );
                    }

                    painter.rect_filled(tray_rect, 2, pal().panel_alt);
                    painter.rect_stroke(
                        tray_rect,
                        2,
                        egui::Stroke::new(1.0, pal().border),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        tray_rect.left_center() + egui::vec2(8.0, 0.0),
                        Align2::LEFT_CENTER,
                        "组件托盘",
                        FontId::proportional(9.0),
                        pal().muted,
                    );
                    painter.text(
                        tray_rect.left_center() + egui::vec2(64.0, 0.0),
                        Align2::LEFT_CENTER,
                        "非可视组件（Timer / ToolTip 等）将停靠在此处",
                        FontId::proportional(8.5),
                        pal().muted,
                    );

                    if form_response.clicked() && !hit_control {
                        form.selected = None;
                    }
                });
        },
    );
}

pub(crate) fn designer_control_rect(
    control: &form_design::DesignerControl,
    client_rect: egui::Rect,
    scale: f32,
) -> egui::Rect {
    egui::Rect::from_min_size(
        client_rect.min
            + egui::vec2(control.x as f32 * scale, control.y as f32 * scale),
        egui::vec2(
            control.width.max(1) as f32 * scale,
            control.height.max(1) as f32 * scale,
        ),
    )
}

pub(crate) fn snap_control_position(
    form: &DesignerForm,
    index: usize,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> (i32, i32, Vec<f32>, Vec<f32>) {
    let mut best_x = 6.0f32;
    let mut best_y = 6.0f32;
    let mut snapped_x = x;
    let mut snapped_y = y;
    let mut guides_v = Vec::new();
    let mut guides_h = Vec::new();

    let mut xs = vec![
        (0, 0.0f32),
        (form.width / 2 - width / 2, form.width as f32 / 2.0),
        (form.width - width, form.width as f32),
    ];
    let mut ys = vec![
        (0, 0.0f32),
        (form.height / 2 - height / 2, form.height as f32 / 2.0),
        (form.height - height, form.height as f32),
    ];
    for (j, other) in form.controls.iter().enumerate() {
        if j == index {
            continue;
        }
        xs.push((other.x, other.x as f32));
        xs.push((other.x + other.width - width, (other.x + other.width) as f32));
        xs.push((
            other.x + other.width / 2 - width / 2,
            (other.x + other.width / 2) as f32,
        ));
        ys.push((other.y, other.y as f32));
        ys.push((other.y + other.height - height, (other.y + other.height) as f32));
        ys.push((
            other.y + other.height / 2 - height / 2,
            (other.y + other.height / 2) as f32,
        ));
    }
    for (candidate, guide) in xs {
        let delta = (candidate - x).abs() as f32;
        if delta <= best_x {
            best_x = delta;
            snapped_x = candidate;
            guides_v = vec![guide];
        }
    }
    for (candidate, guide) in ys {
        let delta = (candidate - y).abs() as f32;
        if delta <= best_y {
            best_y = delta;
            snapped_y = candidate;
            guides_h = vec![guide];
        }
    }
    (snapped_x, snapped_y, guides_v, guides_h)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResizeHandle {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

impl ResizeHandle {
    fn cursor(self) -> egui::CursorIcon {
        match self {
            ResizeHandle::East | ResizeHandle::West => egui::CursorIcon::ResizeHorizontal,
            ResizeHandle::North | ResizeHandle::South => egui::CursorIcon::ResizeVertical,
            ResizeHandle::NorthEast | ResizeHandle::SouthWest => egui::CursorIcon::ResizeNeSw,
            ResizeHandle::NorthWest | ResizeHandle::SouthEast => egui::CursorIcon::ResizeNwSe,
        }
    }
}

pub(crate) fn designer_handle_positions(rect: egui::Rect) -> [(ResizeHandle, egui::Pos2); 8] {
    [
        (ResizeHandle::NorthWest, rect.left_top()),
        (ResizeHandle::North, rect.center_top()),
        (ResizeHandle::NorthEast, rect.right_top()),
        (ResizeHandle::East, rect.right_center()),
        (ResizeHandle::SouthEast, rect.right_bottom()),
        (ResizeHandle::South, rect.center_bottom()),
        (ResizeHandle::SouthWest, rect.left_bottom()),
        (ResizeHandle::West, rect.left_center()),
    ]
}

pub(crate) fn draw_designer_handle(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_filled(rect, 1, Color32::from_rgb(255, 255, 255));
    painter.rect_stroke(
        rect,
        1,
        egui::Stroke::new(1.2, Color32::from_rgb(0, 120, 212)),
        egui::StrokeKind::Inside,
    );
}

pub(crate) fn draw_designer_selection(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_stroke(
        rect,
        0,
        egui::Stroke::new(1.5, Color32::from_rgb(0, 120, 212)),
        egui::StrokeKind::Outside,
    );
}

pub(crate) fn apply_control_resize(
    control: &mut form_design::DesignerControl,
    handle: ResizeHandle,
    delta: egui::Vec2,
    form_width: i32,
    form_height: i32,
) {
    let dx = delta.x.round() as i32;
    let dy = delta.y.round() as i32;
    let round4 = |value: i32| (value as f32 / 4.0).round() as i32 * 4;
    let mut x = control.x;
    let mut y = control.y;
    let mut width = control.width;
    let mut height = control.height;

    if matches!(
        handle,
        ResizeHandle::West | ResizeHandle::NorthWest | ResizeHandle::SouthWest
    ) {
        x += dx;
        width -= dx;
    }
    if matches!(
        handle,
        ResizeHandle::East | ResizeHandle::NorthEast | ResizeHandle::SouthEast
    ) {
        width += dx;
    }
    if matches!(
        handle,
        ResizeHandle::North | ResizeHandle::NorthEast | ResizeHandle::NorthWest
    ) {
        y += dy;
        height -= dy;
    }
    if matches!(
        handle,
        ResizeHandle::South | ResizeHandle::SouthEast | ResizeHandle::SouthWest
    ) {
        height += dy;
    }

    // Keep the dragged edge on the 4 px alignment grid, matching the move snapping.
    if matches!(
        handle,
        ResizeHandle::East | ResizeHandle::NorthEast | ResizeHandle::SouthEast
    ) {
        width = round4(x + width) - x;
    }
    if matches!(
        handle,
        ResizeHandle::West | ResizeHandle::NorthWest | ResizeHandle::SouthWest
    ) {
        let right = x + width;
        x = round4(x);
        width = right - x;
    }
    if matches!(
        handle,
        ResizeHandle::South | ResizeHandle::SouthEast | ResizeHandle::SouthWest
    ) {
        height = round4(y + height) - y;
    }
    if matches!(
        handle,
        ResizeHandle::North | ResizeHandle::NorthEast | ResizeHandle::NorthWest
    ) {
        let bottom = y + height;
        y = round4(y);
        height = bottom - y;
    }

    const MIN_SIZE: i32 = 8;
    if width < MIN_SIZE {
        if matches!(
            handle,
            ResizeHandle::West | ResizeHandle::NorthWest | ResizeHandle::SouthWest
        ) {
            x -= MIN_SIZE - width;
        }
        width = MIN_SIZE;
    }
    if height < MIN_SIZE {
        if matches!(
            handle,
            ResizeHandle::North | ResizeHandle::NorthEast | ResizeHandle::NorthWest
        ) {
            y -= MIN_SIZE - height;
        }
        height = MIN_SIZE;
    }
    x = x.clamp(0, form_width.saturating_sub(width).max(0));
    y = y.clamp(0, form_height.saturating_sub(height).max(0));
    control.x = x;
    control.y = y;
    control.width = width.min(form_width - x).max(MIN_SIZE);
    control.height = height.min(form_height - y).max(MIN_SIZE);
}

pub(crate) fn draw_widget_glyph(painter: &egui::Painter, rect: egui::Rect, kind: WidgetKind) {
    let ink = pal().text;
    let accent = pal().accent;
    let surface = pal().editor_bg;
    let border = pal().border;
    let r = egui::Rect::from_center_size(rect.center(), egui::vec2(14.0, 10.0));
    match kind {
        WidgetKind::Button => {
            painter.rect_filled(r, 2, surface);
            painter.rect_stroke(r, 2, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            painter.text(
                r.center(),
                Align2::CENTER_CENTER,
                "B",
                FontId::proportional(7.0),
                ink,
            );
        }
        WidgetKind::Label => {
            painter.text(
                r.center(),
                Align2::CENTER_CENTER,
                "A",
                FontId::proportional(9.0),
                ink,
            );
        }
        WidgetKind::TextBox | WidgetKind::PasswordBox => {
            painter.rect_filled(r, 0, surface);
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    r.left_center() + egui::vec2(3.0, 0.0),
                    r.left_center() + egui::vec2(3.0, 0.0),
                ],
                egui::Stroke::new(3.0, accent),
            );
            if kind == WidgetKind::PasswordBox {
                painter.circle_filled(r.center(), 1.0, ink);
                painter.circle_filled(r.center() + egui::vec2(3.0, 0.0), 1.0, ink);
            }
        }
        WidgetKind::MultilineTextBox => {
            painter.rect_filled(r, 0, surface);
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            for i in 0..3 {
                let y = r.top() + 2.5 + i as f32 * 2.8;
                painter.line_segment(
                    [egui::pos2(r.left() + 3.0, y), egui::pos2(r.right() - 3.0, y)],
                    egui::Stroke::new(0.8, border),
                );
            }
        }
        WidgetKind::CheckBox => {
            let b = egui::Rect::from_center_size(r.center() - egui::vec2(2.0, 0.0), egui::vec2(8.0, 8.0));
            painter.rect_filled(b, 0, surface);
            painter.rect_stroke(b, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            painter.line_segment(
                [b.left_top() + egui::vec2(2.0, 4.0), b.center() + egui::vec2(0.0, 2.0)],
                egui::Stroke::new(1.0, accent),
            );
            painter.line_segment(
                [b.center() + egui::vec2(0.0, 2.0), b.right_top() + egui::vec2(-2.0, 2.0)],
                egui::Stroke::new(1.0, accent),
            );
            painter.text(
                r.right_center() - egui::vec2(1.0, 0.0),
                Align2::RIGHT_CENTER,
                "C",
                FontId::proportional(6.5),
                ink,
            );
        }
        WidgetKind::RadioButton => {
            painter.circle_filled(r.center(), 4.0, surface);
            painter.circle_stroke(r.center(), 4.0, egui::Stroke::new(1.0, border));
            painter.circle_filled(r.center(), 1.6, accent);
        }
        WidgetKind::ComboBox => {
            painter.rect_filled(r, 0, surface);
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            let right = egui::Rect::from_min_max(
                egui::pos2(r.right() - 5.0, r.top()),
                egui::pos2(r.right(), r.bottom()),
            );
            painter.rect_filled(right, 0, pal().panel_alt);
            painter.text(
                right.center(),
                Align2::CENTER_CENTER,
                "▾",
                FontId::proportional(7.0),
                ink,
            );
        }
        WidgetKind::ListBox => {
            painter.rect_filled(r, 0, surface);
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            for i in 0..3 {
                let y = r.top() + 2.5 + i as f32 * 2.8;
                painter.line_segment(
                    [egui::pos2(r.left() + 2.0, y), egui::pos2(r.right() - 2.0, y)],
                    egui::Stroke::new(0.7, border),
                );
            }
        }
        WidgetKind::GroupBox => {
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            painter.line_segment(
                [egui::pos2(r.left() + 3.0, r.top()), egui::pos2(r.left() + 9.0, r.top())],
                egui::Stroke::new(1.0, pal().panel_alt),
            );
            painter.text(
                r.left_top() + egui::vec2(4.0, -1.0),
                Align2::LEFT_CENTER,
                "G",
                FontId::proportional(6.5),
                ink,
            );
        }
        WidgetKind::Panel => {
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
        }
        WidgetKind::LinkLabel => {
            painter.text(
                r.center(),
                Align2::CENTER_CENTER,
                "L",
                FontId::proportional(9.0),
                Color32::from_rgb(0, 102, 204),
            );
            painter.line_segment(
                [
                    r.left_bottom() + egui::vec2(1.0, -1.0),
                    r.right_bottom() + egui::vec2(-1.0, -1.0),
                ],
                egui::Stroke::new(0.8, Color32::from_rgb(0, 102, 204)),
            );
        }
        WidgetKind::ProgressBar => {
            painter.rect_filled(r, 1, surface);
            painter.rect_stroke(r, 1, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            let fill = egui::Rect::from_min_size(r.min + egui::vec2(1.0, 1.0), egui::vec2(r.width() * 0.6, r.height() - 2.0));
            painter.rect_filled(fill, 1, Color32::from_rgb(6, 176, 37));
        }
        WidgetKind::TrackBar => {
            let y = r.center().y;
            painter.line_segment(
                [egui::pos2(r.left() + 2.0, y), egui::pos2(r.right() - 2.0, y)],
                egui::Stroke::new(1.5, border),
            );
            for i in 0..5 {
                let x = r.left() + 2.0 + i as f32 * (r.width() - 4.0) / 4.0;
                painter.line_segment(
                    [egui::pos2(x, y - 1.5), egui::pos2(x, y + 1.5)],
                    egui::Stroke::new(0.7, border),
                );
            }
            painter.circle_filled(egui::pos2(r.left() + 2.0 + (r.width() - 4.0) * 0.4, y), 3.0, accent);
        }
        WidgetKind::DateTimePicker => {
            painter.rect_filled(r, 0, surface);
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            painter.text(
                r.left_center() + egui::vec2(2.0, 0.0),
                Align2::LEFT_CENTER,
                "11/28",
                FontId::proportional(6.3),
                ink,
            );
            let cal = egui::Rect::from_min_size(
                egui::pos2(r.right() - 7.0, r.top() + 2.0),
                egui::vec2(5.0, 6.0),
            );
            painter.rect_stroke(cal, 0, egui::Stroke::new(0.8, border), egui::StrokeKind::Inside);
            painter.line_segment(
                [egui::pos2(cal.left(), cal.top() + 2.0), egui::pos2(cal.right(), cal.top() + 2.0)],
                egui::Stroke::new(0.8, border),
            );
        }
        WidgetKind::Separator => {
            painter.line_segment(
                [egui::pos2(r.left(), r.center().y), egui::pos2(r.right(), r.center().y)],
                egui::Stroke::new(1.0, border),
            );
            painter.line_segment(
                [egui::pos2(r.left(), r.center().y + 1.0), egui::pos2(r.right(), r.center().y + 1.0)],
                egui::Stroke::new(1.0, pal().panel_alt),
            );
        }
        WidgetKind::NavigationView => {
            painter.rect_filled(r, 0, surface);
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            let rail = (r.width() * 0.3).clamp(6.0, 12.0);
            let rail_rect = egui::Rect::from_min_size(r.min, egui::vec2(rail, r.height()));
            painter.rect_filled(rail_rect, 0, pal().panel_alt);
            for row in 0..3 {
                let y = r.top() + 2.0 + row as f32 * (r.height() / 4.0).max(2.0);
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(rail_rect.left() + 1.0, y),
                        egui::vec2((rail - 2.0).max(1.0), 1.6),
                    ),
                    0,
                    if row == 0 { accent } else { border },
                );
            }
        }
        WidgetKind::Chart => {
            painter.rect_filled(r, 0, surface);
            painter.rect_stroke(r, 0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
            painter.line_segment(
                [egui::pos2(r.left() + 1.0, r.top() + 1.0), egui::pos2(r.left() + 1.0, r.bottom() - 1.0)],
                egui::Stroke::new(0.8, border),
            );
            painter.line_segment(
                [egui::pos2(r.left() + 1.0, r.bottom() - 1.0), egui::pos2(r.right() - 1.0, r.bottom() - 1.0)],
                egui::Stroke::new(0.8, border),
            );
            for (i, ratio) in [0.4f32, 0.7, 0.3, 0.85].iter().enumerate() {
                let h = (r.height() - 3.0) * ratio;
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(r.left() + 2.5 + i as f32 * 3.0, r.bottom() - 1.0 - h),
                        egui::vec2(2.0, h),
                    ),
                    0,
                    accent,
                );
            }
        }
    }
}
pub(crate) fn draw_designer_control(
    painter: &egui::Painter,
    rect: egui::Rect,
    control: &form_design::DesignerControl,
    selected: bool,
    scale: f32,
    theme: &str,
) {
    let clipped = painter.with_clip_rect(rect.expand(2.0));
    // 与 System.UI::Theme 的令牌保持同一组颜色，设计器预览不另起一套“好看但运行时走样”的配色。
    let (surface, face, ink, muted, line, accent) = match theme {
        "Slate" => (
            Color32::from_rgb(237, 239, 242),
            Color32::from_rgb(248, 250, 251),
            Color32::from_rgb(22, 32, 43),
            Color32::from_rgb(96, 108, 118),
            Color32::from_rgb(184, 194, 200),
            Color32::from_rgb(47, 93, 98),
        ),
        "Paper" => (
            Color32::from_rgb(250, 247, 240),
            Color32::from_rgb(255, 253, 247),
            Color32::from_rgb(43, 38, 32),
            Color32::from_rgb(118, 104, 86),
            Color32::from_rgb(216, 201, 180),
            Color32::from_rgb(107, 78, 46),
        ),
        _ => (
            Color32::from_rgb(247, 248, 250),
            Color32::from_rgb(255, 255, 255),
            Color32::from_rgb(31, 35, 40),
            Color32::from_rgb(107, 114, 128),
            Color32::from_rgb(199, 205, 212),
            Color32::from_rgb(27, 58, 92),
        ),
    };
    let blue = accent;
    let font = FontId::proportional((10.0 * scale).clamp(8.0, 11.0));
    let small = FontId::proportional((8.5 * scale).clamp(7.0, 9.5));
    let _ = selected;

    match control.kind {
        WidgetKind::Button => {
            clipped.rect_filled(rect, 2, face);
            clipped.rect_stroke(
                rect,
                2,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            clipped.text(
                rect.center(),
                Align2::CENTER_CENTER,
                &control.text,
                font,
                ink,
            );
        }
        WidgetKind::Label => {
            clipped.text(
                rect.left_center() + egui::vec2(2.0, 0.0),
                Align2::LEFT_CENTER,
                if control.text.is_empty() {
                    &control.name
                } else {
                    &control.text
                },
                font,
                ink,
            );
        }
        WidgetKind::TextBox | WidgetKind::MultilineTextBox | WidgetKind::PasswordBox => {
            clipped.rect_filled(rect, 0, surface);
            clipped.rect_stroke(
                rect,
                0,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            if control.kind == WidgetKind::PasswordBox {
                let dots = (rect.width() / (6.0 * scale).max(4.0)).min(18.0) as usize;
                let mut text = String::new();
                for _ in 0..dots.max(4) {
                    text.push('●');
                }
                clipped.text(
                    rect.left_center() + egui::vec2(4.0, 0.0),
                    Align2::LEFT_CENTER,
                    text,
                    small.clone(),
                    muted,
                );
            } else {
                let text = if control.text.is_empty() {
                    control.name.as_str()
                } else {
                    control.text.as_str()
                };
                clipped.text(
                    rect.left_top() + egui::vec2(4.0, 3.0),
                    Align2::LEFT_TOP,
                    text,
                    small.clone(),
                    if control.text.is_empty() { muted } else { ink },
                );
                if control.kind == WidgetKind::MultilineTextBox {
                    for i in 1..3 {
                        let y = rect.top() + 4.0 + i as f32 * 10.0 * scale;
                        if y < rect.bottom() - 3.0 {
                            clipped.line_segment(
                                [
                                    egui::pos2(rect.left() + 4.0, y),
                                    egui::pos2(rect.right() - 5.0, y),
                                ],
                                egui::Stroke::new(0.6, Color32::from_rgb(210, 214, 220)),
                            );
                        }
                    }
                }
            }
        }
        WidgetKind::CheckBox => {
            let size = (13.0 * scale).clamp(8.0, 13.0);
            let box_rect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + size * 0.5 + 1.0, rect.center().y),
                egui::vec2(size, size),
            );
            clipped.rect_filled(box_rect, 0, surface);
            clipped.rect_stroke(
                box_rect,
                0,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            clipped.text(
                egui::pos2(box_rect.right() + 5.0, rect.center().y),
                Align2::LEFT_CENTER,
                &control.text,
                small.clone(),
                ink,
            );
        }
        WidgetKind::RadioButton => {
            let radius = (6.5 * scale).clamp(4.0, 6.5);
            let center = egui::pos2(rect.left() + radius + 2.0, rect.center().y);
            clipped.circle_filled(center, radius, surface);
            clipped.circle_stroke(center, radius, egui::Stroke::new(1.0, line));
            clipped.text(
                egui::pos2(center.x + radius + 5.0, rect.center().y),
                Align2::LEFT_CENTER,
                &control.text,
                small.clone(),
                ink,
            );
        }
        WidgetKind::ComboBox => {
            clipped.rect_filled(rect, 0, surface);
            clipped.rect_stroke(
                rect,
                0,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            let arrow_w = (18.0 * scale).clamp(13.0, 18.0);
            let arrow_rect = egui::Rect::from_min_max(
                egui::pos2(rect.right() - arrow_w, rect.top()),
                egui::pos2(rect.right(), rect.bottom()),
            );
            clipped.rect_filled(arrow_rect, 0, Color32::from_rgb(238, 238, 238));
            clipped.line_segment(
                [
                    egui::pos2(arrow_rect.left(), rect.top()),
                    egui::pos2(arrow_rect.left(), rect.bottom()),
                ],
                egui::Stroke::new(1.0, line),
            );
            clipped.text(
                arrow_rect.center(),
                Align2::CENTER_CENTER,
                "▾",
                small.clone(),
                ink,
            );
            clipped.text(
                rect.left_center() + egui::vec2(4.0, 0.0),
                Align2::LEFT_CENTER,
                control.name.as_str(),
                small.clone(),
                muted,
            );
        }
        WidgetKind::ListBox => {
            clipped.rect_filled(rect, 0, surface);
            clipped.rect_stroke(
                rect,
                0,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            let y = rect.top() + 4.0 + 12.0 * scale;
            if y < rect.bottom() {
                clipped.line_segment(
                    [
                        egui::pos2(rect.left() + 2.0, y),
                        egui::pos2(rect.right() - 2.0, y),
                    ],
                    egui::Stroke::new(0.6, Color32::from_rgb(220, 224, 229)),
                );
            }
            clipped.text(
                rect.left_top() + egui::vec2(4.0, 4.0),
                Align2::LEFT_TOP,
                control.name.as_str(),
                small.clone(),
                muted,
            );
        }
        WidgetKind::GroupBox => {
            clipped.rect_filled(rect, 0, face);
            clipped.rect_stroke(
                rect,
                0,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            let title = if control.text.is_empty() {
                control.name.as_str()
            } else {
                control.text.as_str()
            };
            let title_width = (title.chars().count() as f32 * 7.0 * scale)
                .min((rect.width() - 12.0).max(4.0));
            clipped.rect_filled(
                egui::Rect::from_min_size(
                    rect.left_top() + egui::vec2(7.0, -1.0),
                    egui::vec2(title_width + 4.0, 11.0 * scale),
                ),
                0,
                face,
            );
            clipped.text(
                rect.left_top() + egui::vec2(8.0, 0.0),
                Align2::LEFT_TOP,
                title,
                small.clone(),
                ink,
            );
        }
        WidgetKind::Panel => {
            clipped.rect_filled(rect, 0, face);
            clipped.text(
                rect.left_top() + egui::vec2(5.0, 4.0),
                Align2::LEFT_TOP,
                control.name.as_str(),
                small.clone(),
                muted,
            );
        }
        WidgetKind::LinkLabel => {
            let text = if control.text.is_empty() {
                control.name.as_str()
            } else {
                control.text.as_str()
            };
            clipped.text(
                rect.left_center() + egui::vec2(1.0, 0.0),
                Align2::LEFT_CENTER,
                text,
                small.clone(),
                blue,
            );
            clipped.line_segment(
                [
                    egui::pos2(rect.left() + 1.0, rect.bottom() - 2.0),
                    egui::pos2(
                        (rect.left() + text.chars().count() as f32 * 7.0 * scale)
                            .min(rect.right()),
                        rect.bottom() - 2.0,
                    ),
                ],
                egui::Stroke::new(0.8, blue),
            );
        }
        WidgetKind::ProgressBar => {
            clipped.rect_filled(rect, 2, Color32::from_rgb(230, 230, 230));
            clipped.rect_stroke(
                rect,
                2,
                egui::Stroke::new(1.0, Color32::from_rgb(150, 158, 168)),
                egui::StrokeKind::Inside,
            );
            let inset = egui::vec2(2.0, 2.0);
            let fill = egui::Rect::from_min_size(
                rect.min + inset,
                egui::vec2(
                    ((rect.width() - 4.0) * 0.6).max(1.0),
                    (rect.height() - 4.0).max(1.0),
                ),
            );
            clipped.rect_filled(fill, 1, Color32::from_rgb(6, 176, 37));
        }
        WidgetKind::TrackBar => {
            let y = rect.center().y;
            let left = rect.left() + 7.0;
            let right = rect.right() - 7.0;
            clipped.line_segment(
                [egui::pos2(left, y), egui::pos2(right, y)],
                egui::Stroke::new(1.5, Color32::from_rgb(150, 158, 168)),
            );
            for i in 0..=10 {
                let x = left + (right - left) * i as f32 / 10.0;
                clipped.line_segment(
                    [egui::pos2(x, y - 2.0), egui::pos2(x, y + 2.0)],
                    egui::Stroke::new(0.6, Color32::from_rgb(170, 176, 185)),
                );
            }
            clipped.circle_filled(
                egui::pos2(left + (right - left) * 0.4, y),
                (5.0 * scale).clamp(3.0, 5.0),
                Color32::from_rgb(0, 120, 212),
            );
        }
        WidgetKind::DateTimePicker => {
            clipped.rect_filled(rect, 0, surface);
            clipped.rect_stroke(
                rect,
                0,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            let button_w = (18.0 * scale).clamp(14.0, 18.0);
            let button_rect = egui::Rect::from_min_max(
                egui::pos2(rect.right() - button_w, rect.top()),
                egui::pos2(rect.right(), rect.bottom()),
            );
            clipped.rect_filled(button_rect, 0, Color32::from_rgb(238, 238, 238));
            clipped.line_segment(
                [
                    egui::pos2(button_rect.left(), rect.top()),
                    egui::pos2(button_rect.left(), rect.bottom()),
                ],
                egui::Stroke::new(1.0, line),
            );
            clipped.text(
                button_rect.center(),
                Align2::CENTER_CENTER,
                "▦",
                small.clone(),
                ink,
            );
            clipped.text(
                rect.left_center() + egui::vec2(4.0, 0.0),
                Align2::LEFT_CENTER,
                "2026/11/28",
                small.clone(),
                ink,
            );
        }
        WidgetKind::Separator => {
            let y = rect.center().y;
            clipped.line_segment(
                [
                    egui::pos2(rect.left(), y),
                    egui::pos2(rect.right(), y),
                ],
                egui::Stroke::new(1.0, Color32::from_rgb(160, 160, 160)),
            );
            clipped.line_segment(
                [
                    egui::pos2(rect.left(), y + 1.0),
                    egui::pos2(rect.right(), y + 1.0),
                ],
                egui::Stroke::new(1.0, Color32::from_rgb(255, 255, 255)),
            );
        }
        WidgetKind::NavigationView => {
            // 左侧导航条 + 右侧内容区，导航条里三条占位项。
            clipped.rect_filled(rect, 0, surface);
            clipped.rect_stroke(
                rect,
                0,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            let rail = (rect.width() * 0.28).clamp(28.0, 96.0);
            let rail_rect = egui::Rect::from_min_size(rect.min, egui::vec2(rail, rect.height()));
            clipped.rect_filled(rail_rect, 0, face);
            clipped.line_segment(
                [
                    egui::pos2(rail_rect.right(), rect.top()),
                    egui::pos2(rail_rect.right(), rect.bottom()),
                ],
                egui::Stroke::new(1.0, line),
            );
            let item_h = (rect.height() / 6.0).clamp(6.0, 14.0);
            for row in 0..3 {
                let y = rect.top() + item_h * (row as f32 * 1.2 + 0.6);
                let item = egui::Rect::from_min_size(
                    egui::pos2(rail_rect.left() + 2.0, y),
                    egui::vec2((rail - 4.0).max(2.0), item_h * 0.72),
                );
                if row == 0 {
                    clipped.rect_filled(item, 2, blue.gamma_multiply(0.25));
                }
                clipped.text(
                    item.left_center() + egui::vec2(2.0, 0.0),
                    Align2::LEFT_CENTER,
                    match row {
                        0 => "首页",
                        1 => "列表",
                        _ => "设置",
                    },
                    small.clone(),
                    if row == 0 { ink } else { muted },
                );
            }
            clipped.text(
                egui::pos2(rail_rect.right() + 6.0, rect.top() + 4.0),
                Align2::LEFT_TOP,
                control.name.as_str(),
                small.clone(),
                muted,
            );
        }
        WidgetKind::Chart => {
            // 坐标轴 + 柱状序列，用固定比例画，只用于设计期预览。
            clipped.rect_filled(rect, 0, surface);
            clipped.rect_stroke(
                rect,
                0,
                egui::Stroke::new(1.0, line),
                egui::StrokeKind::Inside,
            );
            let pad = (4.0 * scale).clamp(3.0, 6.0);
            let plot = egui::Rect::from_min_max(
                rect.min + egui::vec2(pad, pad),
                rect.max - egui::vec2(pad * 0.6, pad * 1.6),
            );
            clipped.line_segment(
                [
                    egui::pos2(plot.left(), plot.top()),
                    egui::pos2(plot.left(), plot.bottom()),
                ],
                egui::Stroke::new(1.0, line),
            );
            clipped.line_segment(
                [
                    egui::pos2(plot.left(), plot.bottom()),
                    egui::pos2(plot.right(), plot.bottom()),
                ],
                egui::Stroke::new(1.0, line),
            );
            let ratios = [0.42f32, 0.68, 0.31, 0.85, 0.55];
            let step = plot.width() / ratios.len() as f32;
            let bar_w = (step * 0.55).max(2.0);
            for (i, ratio) in ratios.iter().enumerate() {
                let h = (plot.height() - 2.0) * ratio;
                let bar = egui::Rect::from_min_size(
                    egui::pos2(plot.left() + step * i as f32 + (step - bar_w) * 0.5, plot.bottom() - h),
                    egui::vec2(bar_w, h),
                );
                clipped.rect_filled(bar, 1, blue.gamma_multiply(0.7));
            }
            clipped.text(
                rect.left_top() + egui::vec2(4.0, 3.0),
                Align2::LEFT_TOP,
                control.name.as_str(),
                small.clone(),
                muted,
            );
        }
    }
}
pub(crate) fn designer_inspector(
    ui: &mut egui::Ui,
    form: &mut DesignerForm,
    view: &mut DesignerViewState,
    action: &mut DesignerAction,
    width: f32,
    height: f32,
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        Layout::top_down(Align::LEFT),
        |ui| {
            egui::Frame::NONE
                .fill(pal().panel)
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("属性")
                                .color(pal().text)
                                .strong()
                                .size(11.5),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new("Properties")
                                    .color(pal().muted)
                                    .size(8.5),
                            );
                        });
                    });
                    ui.add_space(3.0);

                    let object_text = match form.selected {
                        Some(index) if index < form.controls.len() => {
                            let control = &form.controls[index];
                            format!(
                                "{}  ·  {}",
                                control.kind.english_label(),
                                control.name
                            )
                        }
                        _ => format!("Form  ·  {}", form.title),
                    };
                    egui::ComboBox::from_id_salt(("designer_object", form.title.clone()))
                        .selected_text(RichText::new(object_text).size(9.5))
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(form.selected.is_none(), "窗体 Form")
                                .clicked()
                            {
                                form.selected = None;
                            }
                            let controls: Vec<(usize, String)> = form
                                .controls
                                .iter()
                                .enumerate()
                                .map(|(index, control)| {
                                    (
                                        index,
                                        format!(
                                            "#{:02}  {}  {}",
                                            index + 1,
                                            control.kind.english_label(),
                                            control.name
                                        ),
                                    )
                                })
                                .collect();
                            for (index, label) in controls {
                                if ui
                                    .selectable_label(form.selected == Some(index), label)
                                    .clicked()
                                {
                                    form.selected = Some(index);
                                }
                            }
                        });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(!view.events_tab, RichText::new("属性").size(9.5))
                            .clicked()
                        {
                            view.events_tab = false;
                        }
                        if ui
                            .selectable_label(view.events_tab, RichText::new("事件").size(9.5))
                            .clicked()
                        {
                            view.events_tab = true;
                        }
                    });
                    ui.add_space(3.0);
                    ui.add(
                        TextEdit::singleline(&mut view.filter)
                            .hint_text("搜索属性 / 事件")
                            .desired_width(ui.available_width())
                            .font(egui::TextStyle::Small),
                    );
                    ui.separator();

                    let available = (ui.available_height() - 84.0).max(80.0);
                    ScrollArea::vertical()
                        .id_salt(("designer_inspector", form.title.clone()))
                        .max_height(available)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if view.events_tab {
                                designer_events(ui, form, action);
                            } else {
                                designer_properties(ui, form, action, &view.filter);
                            }
                        });

                    ui.add_space(4.0);
                    ui.separator();
                    if let Some(index) = form.selected {
                        if index < form.controls.len() {
                            ui.horizontal(|ui| {
                                if ui
                                    .add_sized(
                                        egui::vec2((ui.available_width() - 6.0) / 2.0, 24.0),
                                        egui::Button::new(
                                            RichText::new("重置默认值").size(9.0),
                                        )
                                        .fill(pal().panel_alt)
                                        .stroke(egui::Stroke::new(1.0, pal().border)),
                                    )
                                    .clicked()
                                {
                                    form.reset_control(index);
                                    action.changed = true;
                                }
                                if ui
                                    .add_sized(
                                        egui::vec2(ui.available_width(), 24.0),
                                        egui::Button::new(
                                            RichText::new("删除控件").color(pal().red).size(9.5),
                                        )
                                        .fill(pal().panel_alt)
                                        .stroke(egui::Stroke::new(1.0, pal().border)),
                                    )
                                    .clicked()
                                {
                                    form.remove_control(index);
                                    action.changed = true;
                                }
                            });
                        }
                    }
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new("提示：拖动控件移动，拖动蓝色控制点调整尺寸；Delete 删除，方向键按 4 px 移动；双击控件生成默认事件。")
                            .color(pal().muted)
                            .size(8.0),
                    );
                });
        },
    );
}

/// 属性面板的搜索模式：只呈现查询命中的属性，避免长列表里反复滚动。
pub(crate) fn designer_filtered_properties(
    ui: &mut egui::Ui,
    form: &mut DesignerForm,
    index: usize,
    query: &str,
) {
    let control = &mut form.controls[index];
    let mut hit = false;
    if query_matches(query, "Name") {
        hit = true;
        designer_property_row(ui, "Name", false, |ui| {
            designer_text_value(ui, &mut control.name, ui.available_width());
        });
    }
    if query_matches(query, "Text") && control.kind.has_text() {
        hit = true;
        designer_property_row(ui, "Text", true, |ui| {
            designer_text_value(ui, &mut control.text, ui.available_width());
        });
    }
    if query_matches(query, "Location") {
        hit = true;
        designer_property_row(ui, "Location", true, |ui| {
            ui.add(egui::DragValue::new(&mut control.x).speed(1.0));
            ui.add(egui::DragValue::new(&mut control.y).speed(1.0));
        });
    }
    if query_matches(query, "Size") {
        hit = true;
        designer_property_row(ui, "Size", false, |ui| {
            ui.add(egui::DragValue::new(&mut control.width).speed(1.0));
            ui.add(egui::DragValue::new(&mut control.height).speed(1.0));
        });
    }
    if !hit {
        ui.label(
            RichText::new(format!("没有与“{query}”匹配的属性"))
                .color(pal().muted)
                .size(9.0),
        );
    }
}

pub(crate) fn query_matches(query: &str, name: &str) -> bool {
    name.to_lowercase().contains(query)
}

pub(crate) fn designer_properties(
    ui: &mut egui::Ui,
    form: &mut DesignerForm,
    action: &mut DesignerAction,
    filter: &str,
) {
    let Some(index) = form.selected else {
        designer_form_properties(ui, form, action);
        return;
    };
    if index >= form.controls.len() {
        form.selected = None;
        return;
    }
    let query = filter.trim().to_lowercase();
    if !query.is_empty() {
        designer_filtered_properties(ui, form, index, &query);
        return;
    }
    let kind = form.controls[index].kind;
    let id = form.controls[index].id;
    let form_width = form.width;
    let form_height = form.height;

    designer_category(ui, "设计");
    let control = &mut form.controls[index];
    designer_property_row(ui, "Name", false, |ui| {
        if designer_text_value(ui, &mut control.name, ui.available_width()) {
            action.changed = true;
        }
    });
    if kind.has_text() {
        designer_property_row(ui, "Text", true, |ui| {
            if designer_text_value(ui, &mut control.text, ui.available_width()) {
                action.changed = true;
            }
        });
    }
    designer_property_row(ui, "Type", false, |ui| {
        ui.label(
            RichText::new(kind.label())
                .color(pal().text)
                .size(9.5),
        );
    });

    designer_category(ui, "布局");
    designer_property_row(ui, "Location", true, |ui| {
        ui.label(RichText::new("X").color(pal().muted).size(8.5));
        if ui
            .add_sized(
                egui::vec2(52.0, 20.0),
                egui::DragValue::new(&mut control.x).speed(1.0),
            )
            .changed()
        {
            action.changed = true;
        }
        ui.add_space(4.0);
        ui.label(RichText::new("Y").color(pal().muted).size(8.5));
        if ui
            .add_sized(
                egui::vec2(52.0, 20.0),
                egui::DragValue::new(&mut control.y).speed(1.0),
            )
            .changed()
        {
            action.changed = true;
        }
    });
    designer_property_row(ui, "Size", false, |ui| {
        ui.label(RichText::new("W").color(pal().muted).size(8.5));
        if ui
            .add_sized(
                egui::vec2(52.0, 20.0),
                egui::DragValue::new(&mut control.width).speed(1.0),
            )
            .changed()
        {
            action.changed = true;
        }
        ui.add_space(4.0);
        ui.label(RichText::new("H").color(pal().muted).size(8.5));
        if ui
            .add_sized(
                egui::vec2(52.0, 20.0),
                egui::DragValue::new(&mut control.height).speed(1.0),
            )
            .changed()
        {
            action.changed = true;
        }
    });
    control.width = control.width.clamp(8, form_width.max(8));
    control.height = control.height.clamp(8, form_height.max(8));
    control.x = control.x.clamp(0, form_width.saturating_sub(control.width));
    control.y = control
        .y
        .clamp(0, form_height.saturating_sub(control.height));

    if matches!(
        kind,
        WidgetKind::ListBox | WidgetKind::ComboBox
    ) {
        designer_category(ui, "数据");
        designer_property_row(ui, "Items", true, |ui| {
            ui.label(
                RichText::new("通过 AddItem 在代码中添加")
                    .color(pal().muted)
                    .size(8.5),
            );
        });
    } else if kind == WidgetKind::ProgressBar {
        designer_category(ui, "数据");
        designer_property_row(ui, "Value", true, |ui| {
            ui.label(RichText::new("60%（设计预览）").color(pal().muted).size(8.5));
        });
        designer_property_row(ui, "Style", false, |ui| {
            ui.label(RichText::new("Blocks / Smooth").color(pal().muted).size(8.5));
        });
    } else if kind == WidgetKind::TrackBar {
        designer_category(ui, "数据");
        designer_property_row(ui, "Value", true, |ui| {
            ui.label(RichText::new("40%（设计预览）").color(pal().muted).size(8.5));
        });
        designer_property_row(ui, "Maximum", false, |ui| {
            ui.label(RichText::new("10").color(pal().muted).size(8.5));
        });
    } else if kind == WidgetKind::DateTimePicker {
        designer_category(ui, "数据");
        designer_property_row(ui, "Format", true, |ui| {
            ui.label(RichText::new("Short date").color(pal().muted).size(8.5));
        });
    }

    ui.add_space(4.0);
    designer_property_row(ui, "ID", true, |ui| {
        ui.label(
            RichText::new(format!("#{id}"))
                .color(pal().muted)
                .monospace()
                .size(8.5),
        );
    });

    ui.add_space(6.0);
    ui.label(
        RichText::new("这些属性会写回 .viproj；生成代码时映射到 System.UI 的语义化 AddXxx 调用。")
            .color(pal().muted)
            .size(8.0),
    );
}

pub(crate) fn designer_form_properties(
    ui: &mut egui::Ui,
    form: &mut DesignerForm,
    action: &mut DesignerAction,
) {
    designer_category(ui, "外观");
    designer_property_row(ui, "Text", false, |ui| {
        if designer_text_value(ui, &mut form.title, ui.available_width()) {
            action.changed = true;
        }
    });
    designer_property_row(ui, "BackColor", true, |ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 14.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 2, Color32::from_rgb(240, 240, 240));
        ui.painter().rect_stroke(
            rect,
            2,
            egui::Stroke::new(1.0, pal().border),
            egui::StrokeKind::Inside,
        );
        ui.label(RichText::new("Control").color(pal().muted).size(8.5));
    });

    designer_category(ui, "布局");
    designer_property_row(ui, "ClientSize", false, |ui| {
        ui.label(RichText::new("W").color(pal().muted).size(8.5));
        if ui
            .add_sized(
                egui::vec2(56.0, 20.0),
                egui::DragValue::new(&mut form.width).speed(1.0),
            )
            .changed()
        {
            action.changed = true;
        }
        ui.add_space(4.0);
        ui.label(RichText::new("H").color(pal().muted).size(8.5));
        if ui
            .add_sized(
                egui::vec2(56.0, 20.0),
                egui::DragValue::new(&mut form.height).speed(1.0),
            )
            .changed()
        {
            action.changed = true;
        }
    });
    form.width = form.width.clamp(240, 2400);
    form.height = form.height.clamp(180, 1600);

    designer_category(ui, "设计");
    designer_property_row(ui, "Name", true, |ui| {
        ui.label(RichText::new("Form").color(pal().muted).size(8.5));
    });
    designer_property_row(ui, "Controls", false, |ui| {
        ui.label(
            RichText::new(format!("{}", form.controls.len()))
                .color(pal().text)
                .size(9.5),
        );
    });

    ui.add_space(6.0);
    ui.label(
        RichText::new("窗体属性修改后会立即反映到设计画布，并在保存时写回 .viproj。")
            .color(pal().muted)
            .size(8.0),
    );
}

pub(crate) fn designer_events(ui: &mut egui::Ui, form: &mut DesignerForm, action: &mut DesignerAction) {
    let Some(index) = form.selected else {
        ui.add_space(6.0);
        ui.label(
            RichText::new("选择一个控件后，在这里绑定 Click、TextChanged 等事件。")
                .color(pal().muted)
                .size(9.0),
        );
        return;
    };
    if index >= form.controls.len() {
        form.selected = None;
        return;
    }
    let id = form.controls[index].id;
    let kind = form.controls[index].kind;
    // 事件下拉的唯一来源是 form_design::EVENT_TABLE，这里连说明文字一起取，
    // 免得界面和校验各认一套事件名（旧版按钮上还挂着双击）。
    let events = form_design::event_choices(kind);
    ui.label(
        RichText::new(format!("{} · {}", kind.english_label(), form.controls[index].name))
            .color(pal().accent)
            .size(9.0),
    );
    if events.is_empty() {
        ui.add_space(6.0);
        ui.label(
            RichText::new("该控件没有可绑定的命令事件。")
                .color(pal().muted)
                .size(8.5),
        );
        return;
    }
    ui.add_space(4.0);
    for (row, (event, hint)) in events.iter().enumerate() {
        let mut handler = form.handler(id, event).unwrap_or("").to_string();
        let default_handler = form.default_handler(id, event);
        let mut changed = false;
        designer_property_row(ui, event, row % 2 == 1, |ui| {
            let response = ui.add(
                TextEdit::singleline(&mut handler)
                    .hint_text("未绑定")
                    .desired_width(ui.available_width() - 34.0)
                    .font(FontId::proportional(9.0)),
            )
            .on_hover_text(*hint);
            let menu_changed = text_edit_context_menu(ui.ctx(), &response, &mut handler);
            if response.changed() || menu_changed {
                changed = true;
            }
            if handler.trim().is_empty()
                && ui
                    .small_button("生成")
                    .on_hover_text("生成默认处理函数")
                    .clicked()
            {
                handler = default_handler.clone();
                changed = true;
            }
        });
        if changed {
            form.set_handler(id, event, handler);
            action.changed = true;
        }
    }
    ui.add_space(6.0);
    ui.label(
        RichText::new(format!(
            "处理器统一签名：{}，生成代码时在控件上绑 callback。",
            form_design::HANDLER_SIGNATURE
        ))
        .color(pal().muted)
        .size(8.0),
    );
}

pub(crate) fn designer_category(ui: &mut egui::Ui, title: &str) {
    ui.add_space(4.0);
    egui::Frame::NONE
        .fill(pal().panel_alt)
        .inner_margin(egui::Margin::symmetric(5, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(title)
                    .color(pal().accent)
                    .strong()
                    .size(8.5),
            );
        });
}

pub(crate) fn designer_property_row(
    ui: &mut egui::Ui,
    label: &str,
    alt: bool,
    add: impl FnOnce(&mut egui::Ui),
) {
    let fill = if alt {
        pal().panel_alt.gamma_multiply(0.42)
    } else {
        Color32::TRANSPARENT
    };
    egui::Frame::NONE
        .fill(fill)
        .inner_margin(egui::Margin::symmetric(4, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(78.0, 20.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.label(RichText::new(label).color(pal().muted).size(9.0));
                    },
                );
                add(ui);
            });
        });
}

pub(crate) fn designer_text_value(ui: &mut egui::Ui, text: &mut String, width: f32) -> bool {
    let response = ui.add(
        TextEdit::singleline(text)
            .desired_width(width.max(80.0))
            .font(FontId::proportional(9.5)),
    );
    let menu_changed = text_edit_context_menu(ui.ctx(), &response, text);
    response.changed() || menu_changed
}