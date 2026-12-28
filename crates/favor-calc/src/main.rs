//! FavorOS Calculator: basic and scientific modes, keyboard input, live preview, history.
//! `favor-calc --screenshots <dir>` renders off-screen.

mod eval;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

slint::include_modules!();

#[derive(Default)]
struct State {
    expr: String,
    history: Vec<(String, String)>,
    just_evaluated: bool,
}

const OPS: [&str; 6] = ["+", "−", "×", "÷", "^", "%"];

/// Applies one key to the expression. Returns true when "=" was pressed.
pub fn apply(expr: &mut String, token: &str, after_result: bool) -> bool {
    match token {
        "AC" => expr.clear(),
        "⌫" => {
            expr.pop();
        }
        "=" => return true,
        "()" => {
            let open = expr.matches('(').count();
            let close = expr.matches(')').count();
            let last = expr.chars().last();
            let can_close = open > close && last.is_some_and(|c| c.is_ascii_digit() || c == ')' || c == '%' || c == 'π' || c == 'e');
            expr.push(if can_close { ')' } else { '(' });
        }
        t => {
            let is_op = OPS.contains(&t) || t.starts_with('^');
            // A digit after a finished result starts a new expression; an operator continues it.
            if after_result && !is_op {
                expr.clear();
            }
            // Replace a trailing operator instead of stacking two (but keep unary minus after one).
            if is_op && t != "−" {
                if let Some(last) = expr.chars().last() {
                    if OPS.iter().any(|o| o.starts_with(last)) {
                        expr.pop();
                    }
                }
            }
            expr.push_str(t);
        }
    }
    false
}

/// The language writes decimals with a comma (CLDR: de, fr, ru, uk, pt …).
fn decimal_comma(lang: &str) -> bool {
    favor_config::i18n::decimal_comma(lang)
}

fn render(ui: &CalcWindow, st: &State, comma: bool) {
    ui.set_expression(st.expr.as_str().into());
    let preview = if st.expr.is_empty() {
        String::new()
    } else {
        match eval::eval(&st.expr, ui.get_degrees()) {
            Ok(v) if !st.just_evaluated => format!("= {}", eval::format(v, comma)),
            _ => String::new(),
        }
    };
    ui.set_preview(preview.into());
    let h: Vec<SharedString> = st.history.iter().rev().take(8).rev().map(|(e, r)| format!("{e} = {r}").into()).collect();
    ui.set_history(ModelRc::new(VecModel::from(h)));
}

fn wire(ui: &CalcWindow, lang: &str) {
    let comma = decimal_comma(lang);
    ui.set_decimal(if comma { "," } else { "." }.into());
    let st = Rc::new(RefCell::new(State::default()));
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_input(move |t| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let token = if t == "," || t == "." { if comma { "," } else { "." } } else { t.as_str() };
            let was = s.just_evaluated;
            let eq = apply(&mut s.expr, token, was);
            s.just_evaluated = false;
            ui.set_error(false);
            if eq && !s.expr.is_empty() {
                match eval::eval(&s.expr, ui.get_degrees()) {
                    Ok(v) => {
                        let r = eval::format(v, comma);
                        let e = s.expr.clone();
                        s.history.push((e, r.clone()));
                        s.expr = r.replace('\u{202f}', "");
                        s.just_evaluated = true;
                    }
                    Err(e) => {
                        ui.set_error(true);
                        ui.set_preview(
                            match e {
                                eval::Error::DivideByZero => ui.get_t_div_zero(),
                                eval::Error::Domain => ui.get_t_domain(),
                                eval::Error::Syntax => ui.get_t_syntax(),
                            },
                        );
                        ui.set_expression(s.expr.as_str().into());
                        return;
                    }
                }
            }
            render(&ui, &s, comma);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_recall(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let start = s.history.len().saturating_sub(8);
            if let Some((e, _)) = s.history.get(start + i as usize).cloned() {
                s.expr = e;
                s.just_evaluated = false;
            }
            render(&ui, &s, comma);
        });
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots(std::path::Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = CalcWindow::new()?;
    favor_ui::init_app("favor-calc", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    wire(&ui, &settings.locale.language);
    ui.run()?;
    Ok(())
}

fn shots(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = CalcWindow::new()?;
    favor_ui::apply_language("ru");
    ui.global::<Theme>().set_animations(false);
    wire(&ui, "ru");
    for t in ["1", "2", "5", "×", "8", "=", "+", "1", "5", "%"] {
        ui.invoke_input(t.into());
    }
    let (w, h) = favor_ui::shot_size(380, 620);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;
    for (name, sci, dark) in [("basic", false, true), ("scientific", true, false)] {
        ui.set_scientific(sci);
        ui.set_dark(dark);
        // The keys change their colour smoothly.
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.draw_if_needed(|r| drop(r.render(&mut buf, w as usize)));
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let mut out = image::RgbaImage::new(w, h);
        for (px, c) in out.pixels_mut().zip(buf.iter()) {
            *px = image::Rgba([c.red, c.green, c.blue, 255]);
        }
        out.save(dir.join(format!("calc-{name}.png")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_build_expressions() {
        let mut e = String::new();
        for t in ["1", "+", "×", "2"] {
            apply(&mut e, t, false);
        }
        assert_eq!(e, "1×2", "operator replaced");
        apply(&mut e, "()", false);
        assert_eq!(e, "1×2(");
        let mut e = "5".to_string();
        apply(&mut e, "7", true);
        assert_eq!(e, "7", "digit after result starts over");
        let mut e = "5".to_string();
        apply(&mut e, "+", true);
        assert_eq!(e, "5+", "operator after result continues");
        let mut e = "(2+3".to_string();
        apply(&mut e, "()", false);
        assert_eq!(e, "(2+3)");
        let mut e = "2×".to_string();
        apply(&mut e, "−", false);
        assert_eq!(e, "2×−", "unary minus after an operator");
    }
}
