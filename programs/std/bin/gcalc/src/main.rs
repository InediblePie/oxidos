//! `gcalc`: a calculator for the pointer and the keyboard.

mod eval;

use gui::{App, Face, Icon, Key, Look, Rect, Ui, Window, theme};

const BUTTONS: [[&str; 4]; 6] =
    [["C", "(", ")", "⌫"], ["√", "^", "%", "÷"], ["7", "8", "9", "×"], ["4", "5", "6", "−"], ["1", "2", "3", "+"], ["±", "0", ".", "="]];
const HISTORY: usize = 50;

#[derive(Default)]
struct Calculator {
    /// What is being typed.
    line: String,
    /// The line is a result: a digit starts over, an operator goes on with it.
    answered: bool,
    error: Option<eval::Error>,
    /// (calculation, result), newest last.
    history: Vec<(String, String)>,
}

impl Calculator {
    fn press(&mut self, key: &str) {
        self.error = None;
        match key {
            "C" => self.line.clear(),
            "⌫" => {
                self.line.pop();
            }
            "=" => return self.equals(),
            "±" => {
                self.line = match self.line.strip_prefix("−(").and_then(|s| s.strip_suffix(')')) {
                    Some(inner) => inner.to_string(),
                    None if self.line.is_empty() => "−".to_string(),
                    None => format!("−({})", self.line),
                };
            }
            _ => {
                let goes_on = matches!(key, "+" | "−" | "×" | "÷" | "^" | "%");
                if self.answered && !goes_on {
                    self.line.clear();
                }
                self.line.push_str(key);
                if key == "√" {
                    self.line.push('(');
                }
            }
        }
        self.answered = false;
    }

    fn equals(&mut self) {
        if self.line.is_empty() {
            return;
        }
        match eval::evaluate(&self.line) {
            Ok(v) => {
                let result = eval::format(v);
                if self.history.len() == HISTORY {
                    self.history.remove(0);
                }
                self.history.push((std::mem::replace(&mut self.line, result.clone()), result));
                self.answered = true;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn keyboard(&mut self, ui: &mut Ui) {
        for (key, _) in ui.keys() {
            match key {
                Key::Char('*') => self.press("×"),
                Key::Char('/') => self.press("÷"),
                Key::Char('-') => self.press("−"),
                Key::Char('=') | Key::Enter => self.press("="),
                Key::Char(c) if c.is_ascii_alphanumeric() || " +^%().".contains(c) => self.press(c.encode_utf8(&mut [0; 4])),
                Key::Backspace => self.press("⌫"),
                Key::Escape | Key::Delete => self.press("C"),
                Key::Ctrl('c') => ui.copy(self.line.clone()),
                Key::Ctrl('v') => ui.request_paste(),
                _ => {}
            }
        }
        if let Some(text) = &ui.input.paste {
            for c in text.trim().chars().filter(|c| !c.is_control() && *c != ',') {
                self.press(c.encode_utf8(&mut [0; 4]));
            }
        }
    }

    fn display(&mut self, ui: &mut Ui, r: Rect) {
        ui.canvas.rounded(r, 10, theme::WELL);
        let inner = r.w - 24;
        // The last calculations, above what is being typed.
        let rows = ((r.h - 56) / 20).max(0) as usize;
        for (i, (was, result)) in self.history.iter().rev().take(rows).enumerate() {
            let line = ui.fonts.fit(&format!("{was} = {result}"), Face::Regular, theme::FONT_SMALL, inner);
            ui.text_right(Rect::new(r.x + 12, r.bottom() - 76 - i as i32 * 20, inner, 20), &line, Face::Regular, theme::FONT_SMALL, theme::DIM);
        }
        let shown = if self.line.is_empty() { "0" } else { &self.line };
        let size = if ui.fonts.width(shown, Face::Regular, 34) <= inner { 34 } else { 20 };
        // Too long for the small size too: the end is what matters.
        let mut from = 0;
        while ui.fonts.width(&shown[from..], Face::Regular, size) > inner {
            from += shown[from..].chars().next().map_or(1, char::len_utf8);
        }
        ui.text_right(Rect::new(r.x + 12, r.bottom() - 54, inner, 44), &shown[from..], Face::Regular, size, theme::TEXT);
        if let Some(e) = &self.error {
            ui.text_at(Rect::new(r.x + 12, r.bottom() - 42, inner, 20), &e.to_string(), Face::Regular, theme::FONT_SMALL, theme::BAD);
        }
    }
}

impl App for Calculator {
    fn ui(&mut self, ui: &mut Ui) {
        self.keyboard(ui);
        let bounds = ui.canvas.bounds();
        let grid_h = (bounds.h * 2 / 3).min(360);
        self.display(ui, Rect::new(10, 10, bounds.w - 20, bounds.h - grid_h - 20));
        let (cell_w, cell_h) = ((bounds.w - 14) / 4, (grid_h - 6) / BUTTONS.len() as i32);
        for (row, keys) in BUTTONS.iter().enumerate() {
            for (column, key) in keys.iter().enumerate() {
                let r = Rect::new(10 + column as i32 * cell_w, bounds.h - grid_h + row as i32 * cell_h, cell_w - 6, cell_h - 6);
                let look = match *key {
                    "=" => Look::Primary,
                    "C" => Look::Danger,
                    _ => Look::Normal,
                };
                if ui.button_at(r, None, key, look) {
                    self.press(key);
                }
            }
        }
    }
}

fn main() {
    let window = Window::new("Calculator", 320, 460).icon(Icon::Calculator);
    if let Err(e) = gui::run(window, Calculator::default()) {
        eprintln!("gcalc: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_is_carried_on_or_replaced() {
        let mut c = Calculator::default();
        for k in ["1", "2", "+", "3", "="] {
            c.press(k);
        }
        assert_eq!(c.line, "15");
        c.press("×");
        c.press("2");
        c.press("=");
        assert_eq!(c.line, "30");
        c.press("7");
        assert_eq!(c.line, "7");
        c.press("±");
        assert_eq!(c.line, "−(7)");
        c.press("±");
        assert_eq!(c.line, "7");
    }
}
