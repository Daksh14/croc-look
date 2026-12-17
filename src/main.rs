#![warn(clippy::all, clippy::nursery, clippy::cargo)]

use crate::cmd::{Context, Event};
use crate::croc_tui::CrocTui;
use crate::locate::ImplFilter;
use crate::watch::{watch, watch_events};

use std::io::{self, Error, Result, Stdout};
use std::time::Instant;

use clap::{ArgGroup, Parser};
use hotwatch::Hotwatch;
use loading::{Loading, Spinner};
use ratatui::crossterm::{
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};

mod cmd;
mod croc_tui;
mod locate;
mod watch;

type CrocTerminal = Terminal<CrosstermBackend<Stdout>>;

#[derive(Parser, Debug, Clone)]
#[command(author, version, about, long_about = None)]
#[command(group(
    ArgGroup::new("target")
        .required(true)
        .multiple(true)
        .args(["trait_impl", "structure", "function"])
))]
#[command(group(ArgGroup::new("impl_scope").multiple(true).args(["trait_impl", "function"])))]
pub struct Args {
    /// Trait to expand, choose the trait your proc macro is implementing.
    /// With --function, only look for the function inside impls of this trait
    #[arg(short, long)]
    trait_impl: Option<String>,
    /// Type the impl is for, to narrow down --trait-impl or --function
    /// (with --function alone, inherent impls like `impl Foo` count too)
    #[arg(short, long, requires = "impl_scope")]
    impl_for: Option<String>,
    /// Pass the --binary BINARY flag to cargo rustc to expand lib, if not specified, --lib is used
    #[arg(short, long)]
    binary: Option<String>,
    /// Use cargo expand <path>
    #[arg(short, long)]
    path: Option<String>,
    /// Struct macro to expand
    #[arg(short, long)]
    structure: Option<String>,
    /// Function to expand, narrow it down to a method with --trait-impl and/or --impl-for
    #[arg(short, long)]
    function: Option<String>,
    /// Path of the dir/file to watch, if specified then the proc macro output is logged
    /// if a change is detected
    #[arg(short, long)]
    watch: Option<String>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let ctx = Context::new(args);
    let now = Instant::now();

    if let Some(ref file) = ctx.args.watch {
        let (code, ident) = look(&ctx)?;
        enable_raw_mode()?;

        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

        // start listening for file changes
        let watch_file = watch(file, &ctx);
        // setup UI components
        let tui = CrocTui::new(code, ident);

        // start watching all events
        if let Some(err) = watch_events(&ctx).err() {
            end(&mut terminal)?;
            return Err(err);
        };

        // render UI
        if let Some(err) = terminal.draw(|e| tui.render(e, tui.components(now))).err() {
            end(&mut terminal)?;
            return Err(err);
        }

        match watch_file {
            Ok(watch_handler) => {
                // start acting on events
                croc_start(tui, &ctx, watch_handler, file.to_string(), &mut terminal)?;
            }
            Err(err) => {
                end(&mut terminal)?;
                return Err(err);
            }
        }
    } else {
        // stderr, to keep stdout to the code
        let loading = Loading::with_stderr(Spinner::default());
        loading.info("Running..");
        let looked = look(&ctx);
        loading.end();

        println!(
            "\n{}\n\nFinished in {}ms",
            looked?.0,
            now.elapsed().as_millis()
        );
    }

    Ok(())
}

fn croc_start(
    mut tui: CrocTui,
    ctx: &Context,
    mut watch_handler: Hotwatch,
    file: String,
    terminal: &mut CrocTerminal,
) -> Result<()> {
    loop {
        match ctx.main_channel.1.recv() {
            Ok(Event::Interrupt) => {
                watch_handler
                    .unwatch(file)
                    .map_err(|e| error_other(format!("Unwatching error: {}", e)))?;
                break;
            }
            Ok(Event::FileUpdate) => {
                let now = Instant::now();
                tui.code_block(look(ctx)?.0);

                terminal.draw(|e| tui.render(e, tui.components(now)))?;
            }
            Ok(Event::Resize) => {
                let now = Instant::now();

                terminal.draw(|e| tui.render(e, tui.components(now)))?;
            }
            Ok(Event::KeyArrowUp) => {
                let now = Instant::now();
                tui.scroll.scroll_up();

                terminal.draw(|e| tui.scroll_code_block_and_render(e, now))?;
            }
            Ok(Event::KeyArrowDown) => {
                let now = Instant::now();
                tui.scroll.scroll_down();

                terminal.draw(|e| tui.scroll_code_block_and_render(e, now))?;
            }
            Ok(Event::KeyArrowRight) => {
                let now = Instant::now();

                terminal.draw(|e| {
                    tui.scroll.scroll_right(e.area().width);
                    tui.scroll_code_block_and_render(e, now)
                })?;
            }
            Ok(Event::KeyArrowLeft) => {
                let now = Instant::now();
                tui.scroll.scroll_left();

                terminal.draw(|e| tui.scroll_code_block_and_render(e, now))?;
            }
            Err(e) => return Err(error_other(format!("Reciving error: {}", e))),
        }
    }
    end(terminal)?;

    Ok(())
}

fn look(ctx: &Context) -> Result<(String, String)> {
    if let Some(ident) = &ctx.args.function {
        let filter = ImplFilter {
            trait_name: ctx.args.trait_impl.as_deref(),
            impl_for: ctx.args.impl_for.as_deref(),
        };
        let msg = match (filter.trait_name, filter.impl_for) {
            (Some(trait_name), Some(ty)) => {
                format!(
                    "Expanding function: {} in impl {} for {}",
                    ident, trait_name, ty
                )
            }
            (Some(trait_name), None) => {
                format!("Expanding function: {} in impl {}", ident, trait_name)
            }
            (None, Some(ty)) => format!("Expanding function: {} in impls for {}", ident, ty),
            (None, None) => format!("Expanding function: {}", ident),
        };
        return Ok((ctx.c_func(ident, filter)?, msg));
    }

    if let Some(ident) = &ctx.args.trait_impl {
        let msg: String;
        if let Some(struct_ident) = &ctx.args.impl_for {
            msg = format!("Expanding trait: {} for {}", ident, struct_ident);
        } else {
            msg = format!("Expanding trait: {}", ident);
        }
        return Ok((ctx.c_trait(ident, ctx.args.impl_for.as_deref())?, msg));
    }

    if let Some(ident) = &ctx.args.structure {
        return Ok((ctx.c_struct(ident)?, format!("Expanding struct: {}", ident)));
    }

    // Did not find anything
    ctx.send(Event::Interrupt)?;

    Ok((String::new(), String::new()))
}

fn end(terminal: &mut CrocTerminal) -> Result<()> {
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    Ok(())
}

fn error_other(msg: String) -> Error {
    Error::other(msg)
}
