use crate::locate::{loc_function, loc_impl, loc_struct, ImplFilter};
use crate::{error_other, Args};

use std::io::{Result, Write};
use std::process::{Command, Stdio};

use crossbeam_channel::{unbounded, Receiver, Sender};
use proc_macro2::TokenStream;

// Interrupt channel
pub type ChannelSender = Sender<Event>;
pub type Channel = (ChannelSender, Receiver<Event>);

pub enum Event {
    Interrupt,
    FileUpdate,
    Resize,
    KeyArrowUp,
    KeyArrowDown,
    KeyArrowRight,
    KeyArrowLeft,
}

#[derive(Clone)]
pub struct Context {
    pub args: Args,
    pub main_channel: Channel,
}

impl Context {
    pub fn new(args: Args) -> Self {
        let main_channel = unbounded();

        Self { args, main_channel }
    }

    // helper function to send events on channel
    pub fn send(&self, event: Event) -> Result<()> {
        self.main_channel
            .0
            .send(event)
            .map_err(|e| error_other(format!("Cannot send event: {}", e)))
    }

    // to format code using rustfmt (requires rustfmt to be installed)
    pub fn format_code(&self, code: &str) -> Result<String> {
        let formatted = Command::new("rustfmt")
            .args(["--edition", "2021"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .and_then(|mut rustfmt| {
                // UNWRAP: stdin is piped; dropping it closes the pipe so rustfmt can finish
                rustfmt.stdin.take().unwrap().write_all(code.as_bytes())?;
                rustfmt.wait_with_output()
            });

        let res = match formatted {
            Ok(e) if e.status.success() => {
                return Ok(String::from_utf8_lossy(&e.stdout).to_string());
            }
            Ok(e) => Err(error_other(format!(
                "Cannot format code, stdout: {}, stderr: {}",
                String::from_utf8_lossy(&e.stdout),
                String::from_utf8_lossy(&e.stderr)
            ))),
            Err(e) => Err(error_other(format!("Cannot format code: {}", e))),
        };

        // failed since not returned
        self.send(Event::Interrupt)?;
        res
    }

    pub fn c_trait(&self, ident: &str, impl_for: Option<&str>) -> Result<String> {
        let filter = ImplFilter {
            trait_name: Some(ident),
            impl_for,
        };
        let found = loc_impl(expand_tokens(&self.args)?, filter);
        self.format_found(found, "trait impl")
    }

    pub fn c_struct(&self, ident: &str) -> Result<String> {
        let found = loc_struct(ident, expand_tokens(&self.args)?);
        self.format_found(found, "struct")
    }

    /// `filter` narrows the search down to the functions of matching impl blocks
    pub fn c_func(&self, ident: &str, filter: ImplFilter) -> Result<String> {
        let found = loc_function(ident, expand_tokens(&self.args)?, filter);
        self.format_found(found, "function")
    }

    fn format_found(&self, found: Option<String>, kind: &str) -> Result<String> {
        let code = found
            .ok_or_else(|| error_other(format!("Cannot find the {} in the expanded code", kind)))?;
        self.format_code(&code)
    }
}

fn expand_tokens(args: &Args) -> Result<TokenStream> {
    expand(args)?
        .parse()
        .map_err(|e| error_other(format!("Cannot tokenize the expanded code: {}", e)))
}

// requires nightly
pub fn expand(args: &Args) -> Result<String> {
    let mut cmd;

    cmd = Command::new("rustup");
    if let Some(binary) = &args.binary {
        cmd.arg("run")
            .arg("nightly")
            .arg("cargo")
            .arg("rustc")
            .arg("--bin")
            .arg(binary)
            .arg("--profile=check")
            .arg("--")
            .arg("-Zunpretty=expanded");
    } else {
        cmd = Command::new("rustup");
        cmd.arg("run")
            .arg("nightly")
            .arg("cargo")
            .arg("rustc")
            .arg("--lib")
            .arg("--profile=check")
            .arg("--")
            .arg("-Zunpretty=expanded");
    }

    if let Some(path) = &args.path {
        cmd = Command::new("cargo");
        cmd.arg("expand").arg(path);
    }

    let output = cmd.output()?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        // vomit stdout and stderr if it fails
        Err(error_other(format!(
            "Cannot expand code, stdout: {}, stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}
