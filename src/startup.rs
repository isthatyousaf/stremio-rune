//! Desktop launches have no terminal. Keep load failures visible, and never
//! replace an unreadable profile with defaults while the keyring is locked.
use rune::{Align, App, AppSpec, Color, Cursor, Cx, El, Key, TextStyle, Tx, col, row, text};

struct Problem {
    message: String,
}

fn view(problem: &Problem, cx: &mut Cx<Problem>) -> El {
    let fg = Color::srgb(0xffffff);
    let accent = Color::srgb(0x7b5bf5);
    let (w, h) = cx.window_size();
    let u = (w / 46.).min(h / 27.).clamp(10., 16.);
    let label = |title: &str, size, weight| {
        text(title.to_owned())
            .font(TextStyle::new(u * size, weight))
            .color(fg)
    };
    let button = |title: &str| {
        row()
            .role("button")
            .label(title.to_owned())
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .radius(2. * u)
            .px(1.4 * u)
            .h(3.5 * u)
            .center()
            .fill(fg.alpha(0.1))
            .hover(fg.alpha(0.2))
            .child(label(title, 1., 600.))
    };
    col().key("recovery").w_full().h_full().center().gap(1.5*u).padding(2.*u).directional_focus()
        .linear_gradient(41f32.to_radians(),[(0.,Color::srgb(0x0c0b11)),(1.,Color::srgb(0x1a173e))])
        .child(label("Could not open Stremio Rune",1.7,700.))
        .child(label(&problem.message,1.1,500.).wrap().align(Align::Center).max_w(38.*u))
        .child(label("A temporary session starts as a guest. It leaves your saved profile in place and forgets local changes when you quit.",1.,400.)
            .wrap().align(Align::Center).max_w(38.*u).color(fg.alpha(0.65)))
        .child(row().gap(u)
            .child(button("Quit").key("quit").on_press(|_:&mut Problem,tx:&mut Tx|tx.quit()))
            .child(button("Temporary session").key("temporary").on_press(|s:&mut Problem,tx:&mut Tx|{
                let launched=std::env::current_exe().and_then(|path|std::process::Command::new(path).arg("--temporary").spawn());
                if launched.is_ok(){tx.quit();}else{s.message="Unable to start a temporary session.".to_owned();}
            }))
            .child(button("Retry").key("retry").fill(accent).autofocus().on_press(|_:&mut Problem,tx:&mut Tx|tx.relaunch())))
}

pub(crate) fn recover(error: &anyhow::Error) {
    let message = error.to_string();
    let spec = AppSpec {
        min_size: Some((560., 340.)),
        fonts: &[include_bytes!("../assets/PlusJakartaSans.ttf")],
        families: ("Plus Jakarta Sans", "ui-monospace"),
        on_key: Some(|_, e, tx| {
            if e.is_command('q') || e.key == Key::Escape {
                tx.quit();
                true
            } else {
                false
            }
        }),
        ..AppSpec::without_init("Stremio Rune · Recovery", (720., 440.), view)
    };
    App::new(spec)
        .app_id("org.stremio.Rune")
        .init(move || Problem { message })
        .run();
}
