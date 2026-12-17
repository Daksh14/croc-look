use crate::{error_other, Context, Event as LookEvent};

use std::io::Result;
use std::thread;

use hotwatch::{Event, EventKind, Hotwatch};
use ratatui::crossterm::event::{
    read, Event as CrossTermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};

pub fn watch(path: &str, ctx: &Context) -> Result<Hotwatch> {
    let mut hotwatch =
        Hotwatch::new().map_err(|e| error_other(format!("Cannot Initisalize hotwatch: {}", e)))?;

    let ctx = ctx.clone();

    hotwatch
        .watch(path, move |event: Event| {
            // editors that save by replacing the file make a new one
            if let EventKind::Modify(_) | EventKind::Create(_) = event.kind {
                let _ = ctx.send(LookEvent::FileUpdate);
            }
        })
        .map_err(|e| error_other(format!("Cannot Watch file: {}", e)))?;

    Ok(hotwatch)
}

pub fn watch_events(ctx: &Context) -> Result<()> {
    let ctx = ctx.clone();

    thread::spawn(move || loop {
        let event = match read() {
            // some terminals report key releases too
            Ok(CrossTermEvent::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                ..
            })) => match code {
                KeyCode::Char('q') => return ctx.send(LookEvent::Interrupt),
                KeyCode::Char('r') => LookEvent::FileUpdate,
                KeyCode::Up => LookEvent::KeyArrowUp,
                KeyCode::Down => LookEvent::KeyArrowDown,
                KeyCode::Right => LookEvent::KeyArrowRight,
                KeyCode::Left => LookEvent::KeyArrowLeft,
                _ => continue,
            },
            Ok(CrossTermEvent::Resize(_, _)) => LookEvent::Resize,
            _ => continue,
        };

        ctx.send(event)?;
    });

    Ok(())
}
