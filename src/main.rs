//! Window and connection selection belong to the host, never the board view.
mod preferences;
mod sample;

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    actions, prelude::*, px, size, App, Application, Bounds, Focusable, KeyBinding, Menu, MenuItem,
    TitlebarOptions, WindowBounds, WindowOptions,
};
use orbs_client::{BoardClient, LocalClient};
use orbs_ui::BoardView;

actions!(orbs_app, [Quit]);

enum Source {
    Local(PathBuf),
    Sample,
}

fn source() -> Result<Source, &'static str> {
    const USAGE: &str = "Usage: orbs-app [--sample | --socket PATH]";
    let mut args = std::env::args_os().skip(1);
    let choice = match args.next() {
        None => Source::Local(
            dirs::home_dir()
                .ok_or("Cannot locate home directory. Use --socket PATH.")?
                .join(".orboros/supervisor.sock"),
        ),
        Some(arg) if arg == "--sample" => Source::Sample,
        Some(arg) if arg == "--socket" => {
            let path = args.next().filter(|s| !s.is_empty()).ok_or(USAGE)?;
            Source::Local(path.into())
        }
        Some(arg) if arg == "--help" || arg == "-h" => {
            println!("{USAGE}");
            std::process::exit(0);
        }
        _ => return Err(USAGE),
    };
    if args.next().is_some() {
        return Err(USAGE);
    }
    Ok(choice)
}

fn main() {
    let mut preferences = None;
    let (client, label): (Arc<dyn BoardClient>, _) = match source() {
        Ok(Source::Local(path)) => {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            std::path::absolute(&path)
                .unwrap_or_else(|_| path.clone())
                .hash(&mut hasher);
            let bucket = format!("orbs-app/{:016x}", hasher.finish());
            preferences = dirs::config_dir().map(|dir| preferences::Preferences(dir.join(&bucket)));
            let mut local = LocalClient::new(path);
            if let Some(cache) = dirs::cache_dir() {
                local = local.with_cache(cache.join(&bucket));
            }
            (Arc::new(local), "Local")
        }
        Ok(Source::Sample) => (sample::sample(), "Sample"),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };

    Application::new().run(move |cx: &mut App| {
        orbs_ui::install_keymap(cx);
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.set_menus(vec![Menu {
            name: "Orbs".into(),
            items: vec![MenuItem::action("Quit Orbs", Quit)],
        }]);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1320.), px(850.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(700.), px(540.))),
            titlebar: Some(TitlebarOptions {
                title: Some(format!("Orbs · {label}").into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        match cx.open_window(options, move |window, cx| {
            let entity = cx.new(move |cx| {
                let mut board = BoardView::new(client, label, cx);
                if let Some(store) = preferences {
                    board.attach_filters(Arc::new(store), cx);
                }
                if label == "Local" {
                    board.start_polling(cx);
                }
                board
            });
            window.focus(&entity.read(cx).focus_handle(cx));
            entity
        }) {
            Ok(_) => cx.activate(true),
            Err(error) => {
                eprintln!("Could not open Orbs: {error}");
                cx.quit();
            }
        }
    });
}
