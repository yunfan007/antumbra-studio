//! 从 antumbra.rs 拆出的模块（A4）。父模块的私有项对子模块可见，use super::* 直接取。
#![allow(dead_code)]

use super::*;

pub(crate) fn text_edit_context_menu(
    ctx: &egui::Context,
    response: &egui::Response,
    text: &mut String,
) -> bool {
    let mut action = None;
    response.context_menu(|ui| {
        ui.set_min_width(190.0);
        if menu_row(ui, "撤销", "Ctrl+Z") {
            action = Some(EditAction::Undo);
        }
        if menu_row(ui, "重做", "Ctrl+Y") {
            action = Some(EditAction::Redo);
        }
        ui.separator();
        if menu_row(ui, "剪切", "Ctrl+X") {
            action = Some(EditAction::Cut);
        }
        if menu_row(ui, "复制", "Ctrl+C") {
            action = Some(EditAction::Copy);
        }
        if menu_row(ui, "粘贴", "Ctrl+V") {
            action = Some(EditAction::Paste);
        }
        if menu_row(ui, "全选", "Ctrl+A") {
            action = Some(EditAction::SelectAll);
        }
    });
    action
        .map(|action| apply_edit_action(ctx, response.id, text, action))
        .unwrap_or(false)
}

pub(crate) fn clamp_selection(range: CCursorRange, total: usize) -> CCursorRange {
    let [min, max] = range.sorted_cursors();
    CCursorRange::two(
        CCursor::new(min.index.0.min(total)),
        CCursor::new(max.index.0.min(total)),
    )
}

pub(crate) fn apply_edit_action(
    ctx: &egui::Context,
    id: egui::Id,
    text: &mut String,
    action: EditAction,
) -> bool {
    let mut state = TextEditState::load(ctx, id).unwrap_or_default();
    let total = text.chars().count();
    let selection = state.cursor.char_range().map(|r| clamp_selection(r, total));
    let caret = selection
        .map(|r| r.primary)
        .unwrap_or_else(|| CCursor::new(total));
    let mut changed = false;

    match action {
        EditAction::Undo | EditAction::Redo => {
            let current = (
                selection.unwrap_or_else(|| CCursorRange::one(caret)),
                text.clone(),
            );
            let mut undoer = state.undoer();
            let restored = match action {
                EditAction::Undo => undoer.undo(&current).cloned(),
                EditAction::Redo => undoer.redo(&current).cloned(),
                _ => None,
            };
            if let Some((range, restored_text)) = restored {
                text.replace_with(&restored_text);
                state.cursor.set_char_range(Some(range));
                changed = true;
            }
            state.set_undoer(undoer);
        }
        EditAction::Cut => {
            if let Some(range) = selection.filter(|r| !r.is_empty()) {
                let text_to_copy = range.slice_str(text).to_owned();
                ctx.copy_text(text_to_copy.clone());
                let _ = clipboard_set(&text_to_copy);
                let cursor = text.delete_selected(&range);
                state.cursor.set_char_range(Some(CCursorRange::one(cursor)));
                changed = true;
            }
        }
        EditAction::Copy => {
            if let Some(range) = selection.filter(|r| !r.is_empty()) {
                let text_to_copy = range.slice_str(text).to_owned();
                ctx.copy_text(text_to_copy.clone());
                let _ = clipboard_set(&text_to_copy);
            }
        }
        EditAction::Paste => {
            if let Some(pasted) = clipboard_text() {
                let pasted = pasted.replace("\r\n", "\n").replace('\r', "\n");
                if !pasted.is_empty() {
                    let mut cursor = if let Some(range) = selection.filter(|r| !r.is_empty()) {
                        text.delete_selected(&range)
                    } else {
                        caret
                    };
                    text.insert_text_at(&mut cursor, &pasted, usize::MAX);
                    state.cursor.set_char_range(Some(CCursorRange::one(cursor)));
                    changed = true;
                }
            }
        }
        EditAction::SelectAll => {
            state.cursor.set_char_range(Some(CCursorRange::two(
                CCursor::new(0),
                CCursor::new(total),
            )));
        }
    }

    state.store(ctx, id);
    ctx.memory_mut(|mem| mem.request_focus(id));
    changed
}