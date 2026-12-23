use crate::gfx::{Canvas, Color, Rect, Vec2};

#[derive(Default)]
pub struct ComboBoxState {
    pub open: bool,
}

/// Draws a compact labelled combo box. Returns true when the selection changes.
pub fn draw_combo_box(
    d: &mut Canvas,
    rect: Rect,
    label: &str,
    options: &[&str],
    selected: &mut usize,
    state: &mut ComboBoxState,
    click_pos: Option<Vec2>,
    alpha: f32,
    enabled: bool,
    disabled_text: Option<&str>,
) -> bool {
    if options.is_empty() {
        return false;
    }
    *selected = (*selected).min(options.len() - 1);
    if !enabled {
        state.open = false;
    }
    let opacity = if enabled { 1.0 } else { 0.45 };
    let a = (255.0 * alpha * opacity) as u8;
    let text = Color::new(240, 240, 240, a);
    let border = Color::new(100, 100, 100, a);
    let box_rect = Rect::new(rect.x, rect.y + 20.0, rect.width, 28.0);

    d.label(label, rect.x as i32, rect.y as i32, 16, text);
    d.fill_rect(box_rect, Color::new(30, 30, 30, a));
    d.stroke_rect(box_rect, 1.0, border);
    let shown = if enabled {
        options[*selected]
    } else {
        disabled_text.unwrap_or("Disabled")
    };
    d.label(
        shown,
        box_rect.x as i32 + 7,
        box_rect.y as i32 + 6,
        16,
        text,
    );
    if enabled {
        d.label(
            "v",
            (box_rect.x + box_rect.width - 18.0) as i32,
            box_rect.y as i32 + 5,
            16,
            text,
        );
    }

    let mut changed = false;
    if enabled && let Some(click) = click_pos {
        if box_rect.contains(click) {
            state.open = !state.open;
        } else if state.open {
            let mut hit = false;
            for (index, _) in options.iter().enumerate() {
                let option_rect = Rect::new(
                    box_rect.x,
                    box_rect.y + box_rect.height + index as f32 * 28.0,
                    box_rect.width,
                    28.0,
                );
                if option_rect.contains(click) {
                    *selected = index;
                    state.open = false;
                    changed = true;
                    hit = true;
                    break;
                }
            }
            if !hit {
                state.open = false;
            }
        }
    }

    changed
}

/// Draws only the expanded list. Call after neighbouring controls so the popup
/// overlays them instead of changing the surrounding layout.
pub fn draw_combo_box_popup(
    d: &mut Canvas,
    rect: Rect,
    options: &[&str],
    state: &ComboBoxState,
    mouse_pos: Vec2,
    alpha: f32,
) {
    if !state.open {
        return;
    }
    let a = (255.0 * alpha) as u8;
    let text = Color::new(240, 240, 240, a);
    let border = Color::new(100, 100, 100, a);
    let box_rect = Rect::new(rect.x, rect.y + 20.0, rect.width, 28.0);
    for (index, option) in options.iter().enumerate() {
        let option_rect = Rect::new(
            box_rect.x,
            box_rect.y + box_rect.height + index as f32 * 28.0,
            box_rect.width,
            28.0,
        );
        let hovered = option_rect.contains(mouse_pos);
        d.fill_rect(
            option_rect,
            if hovered {
                Color::new(70, 70, 74, a)
            } else {
                Color::new(45, 45, 48, a)
            },
        );
        d.stroke_rect(option_rect, 1.0, border);
        d.label(
            option,
            option_rect.x as i32 + 7,
            option_rect.y as i32 + 6,
            16,
            text,
        );
    }
}
