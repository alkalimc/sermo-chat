use super::*;

pub(super) fn draw(f: &mut Frame, a: &mut State, p: &Palette) {
    let Some(sheet) = &a.settings else { return };
    let area = f.area();
    let width = area.width.saturating_sub(2).min(54);
    let items = sheet.visible();
    let margin = u16::from(area.height >= 12);
    let top = 1 + margin + u16::from(sheet.searchable());
    let note = if sheet.error.is_empty() {
        &sheet.note
    } else {
        &sheet.error
    };
    let notes = if note.is_empty() {
        Vec::new()
    } else {
        wrapped(note, (width - 4).into())
    };
    let height =
        (top + 1 + items.len() as u16 * 2 + notes.len() as u16).clamp(6, area.height - 2 * margin);
    let r = Rect::new((area.width - width) / 2, margin, width, height);
    fill(f, r, p.panel);
    a.targets.clear();
    a.targets.push((area, Tap::Close));
    a.targets.push((r, Tap::Ignore));
    let head = inset(r, 1);
    if !sheet.searchable() {
        put(f, head, 0, "←", p.accent);
    }
    put(
        f,
        Rect::new(head.x + 3, head.y, head.width - 6, 1),
        0,
        &sheet.heading,
        bold(p.panel),
    );
    put(
        f,
        Rect::new(head.right() - 1, head.y, 1, 1),
        0,
        "×",
        p.muted,
    );
    if !sheet.searchable() {
        a.targets.push((
            Rect::new(r.x, r.y, 4, 1),
            Tap::Shortcut(KeyCode::Esc.into()),
        ));
    }
    a.targets
        .push((Rect::new(r.right() - 3, r.y, 3, 1), Tap::Close));
    if let Some((field, edit)) = &sheet.field {
        use crate::chat::session::panel::Field;
        let label = &items[sheet.index].title;
        let cols = (width - 4) as usize;
        let (lines, x, y) = edit.layout(cols);
        let visible = usize::from(height - 4);
        let start = y.saturating_sub(visible - 1);
        let inner = inset(r, 2);
        put(f, inner, 1, label, p.accent);
        for (j, line) in lines.iter().skip(start).take(visible).enumerate() {
            let row = Rect::new(inner.x, r.y + 2 + j as u16, inner.width, 1);
            fill(f, row, p.field);
            put(f, row, 0, line, p.field);
        }
        f.set_cursor_position(Position::new(
            inner.x + x as u16,
            r.y + 2 + (y - start) as u16,
        ));
        let hint = match field {
            Field::Birthday => "MM-DD",
            Field::Quiet => "HH:MM-HH:MM",
            _ => "Ctrl+U",
        };
        put(
            f,
            inset(r, 1),
            height - 1,
            &format!("{hint}  Enter  Esc"),
            p.accent,
        );
        return;
    }
    if sheet.searchable() {
        let edit = &sheet.query;
        let line = Rect::new(r.x + 2, r.y + 1, r.width - 4, 1);
        fill(f, line, p.field);
        let (rows, x, y) = edit.layout(line.width.into());
        if edit.text.is_empty() {
            put(
                f,
                line,
                0,
                &a.label("settings.search", "Search settings", "搜索设置"),
                p.muted,
            );
        } else {
            put(f, line, 0, rows[y], p.field);
        }
        f.set_cursor_position(Position::new(line.x + x as u16, line.y));
    }
    let rows = height - top - 1;
    let note_h = (notes.len() as u16).min(rows.saturating_sub(1));
    let available = rows - note_h;
    let stride = if available >= items.len() as u16 * 2 {
        2
    } else {
        1
    };
    let count = usize::from(available / stride);
    let start = sheet
        .index
        .saturating_sub(count / 2)
        .min(items.len().saturating_sub(count));
    if items.is_empty() {
        center(
            f,
            r,
            top,
            &a.label("settings.search.empty", "No results", "没有找到设置"),
            p.muted,
        );
    }
    // Explanatory text belongs above the destructive action.
    let mut note_y = height - 1 - note_h;
    for (i, item) in items.iter().skip(start).take(count).enumerate() {
        let mut y = top + i as u16 * stride;
        if item.danger && !sheet.note.is_empty() {
            note_y = y;
            y += note_h;
        }
        let slot = Rect::new(r.x, r.y + y, width, 1);
        let selected = sheet.index == start + i;
        let bg = if selected {
            if a.theme.color { p.field } else { p.selected }
        } else {
            p.panel
        };
        fill(f, slot, bg);
        let editing = sheet.time.as_ref().filter(|_| selected);
        let checked = item.selected.map(|checked| {
            if sheet.time.is_some() {
                selected
            } else {
                checked
            }
        });
        let marker = match checked {
            Some(true) => "◉",
            Some(false) => "○",
            None if selected => "›",
            None => "",
        };
        let n = if editing.is_some() {
            6
        } else {
            // Short labels leave room for a full endpoint and model name.
            let available = usize::from(width - 5).saturating_sub(item.title.width());
            item.detail
                .width()
                .min(available.max(usize::from(width / 2))) as u16
        };
        put(
            f,
            inset(slot, 1),
            0,
            marker,
            if checked == Some(false) {
                p.muted
            } else {
                p.accent
            },
        );
        put(
            f,
            Rect::new(slot.x + 3, slot.y, width - n - 5, 1),
            0,
            sheet.heading_for(item, usize::from(width - n - 5)),
            if item.danger { p.danger } else { bg },
        );
        let value = Rect::new(slot.right() - 1 - n, slot.y, n, 1);
        if let Some(edit) = editing {
            fill(
                f,
                value,
                if sheet.replace_time {
                    p.selected
                } else {
                    p.panel
                },
            );
            put(
                f,
                value,
                0,
                &edit.text,
                if sheet.replace_time {
                    p.selected
                } else {
                    p.accent
                },
            );
            f.set_cursor_position(Position::new(value.x + edit.pos as u16, value.y));
        } else {
            put(f, value, 0, &item.detail, p.accent);
        }
        if sheet.time.is_none() {
            a.targets.push((
                Rect {
                    height: stride,
                    ..slot
                },
                Tap::Select(i + start),
            ));
        }
    }
    if note_h > 0 && sheet.error.is_empty() {
        fill(f, Rect::new(r.x, r.y + note_y, width, note_h), p.band);
    }
    for (j, text) in notes.iter().take(note_h.into()).enumerate() {
        put(
            f,
            inset(r, 2),
            note_y + j as u16,
            text,
            if sheet.error.is_empty() {
                p.muted
            } else {
                p.warn
            },
        );
    }
    let footer = if sheet.time.is_some() {
        "HH:MM   Enter   Esc".into()
    } else {
        a.label(
            "tui.open.keys",
            "↑↓ Select   Enter Open   Esc",
            "↑↓ 选择   Enter 打开   Esc",
        )
    };
    let caption = if footer.width() > usize::from(width - 2) {
        "↑↓   Enter   Esc"
    } else {
        &footer
    };
    put(f, inset(r, 1), height - 1, caption, p.accent);
}
