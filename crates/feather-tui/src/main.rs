mod app;
mod bench;
mod commands;
mod dialogs;
mod editor;
mod format;
mod fuzzy;
mod history;
mod logo;
mod metrics;
mod prompt_view;
mod sidebar;
mod theme;
mod transcript;
mod types;
mod ui;

use std::io::Write;
use std::path::PathBuf;

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;

struct Args {
    snapshot: Option<(u16, u16)>,
    session: Option<PathBuf>,
    prompt: Option<String>,
    timeout_secs: u64,
    bench: bool,
}

fn parse_args() -> Args {
    let mut args = Args {
        snapshot: None,
        session: None,
        prompt: None,
        timeout_secs: 180,
        bench: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--snapshot" => {
                let mut size = (120u16, 36u16);
                if let Some(next) = it.next() {
                    if let Some((w, h)) = next.split_once('x') {
                        if let (Ok(w), Ok(h)) = (w.parse(), h.parse()) {
                            size = (w, h);
                        } else {
                            eprintln!("invalid snapshot size: {next}");
                            std::process::exit(2);
                        }
                    } else {
                        eprintln!("invalid snapshot size: {next}");
                        std::process::exit(2);
                    }
                }
                args.snapshot = Some(size);
            }
            "--session" => {
                args.session = it.next().map(PathBuf::from);
            }
            "--prompt" => {
                args.prompt = it.next();
            }
            "--timeout" => {
                if let Some(v) = it.next().and_then(|v| v.parse().ok()) {
                    args.timeout_secs = v;
                }
            }
            "--bench" => {
                args.bench = true;
            }
            "--help" | "-h" => {
                println!(
                    "feather-tui {}\n\nUSAGE:\n    feather-tui [OPTIONS]\n\nOPTIONS:\n    --session DIR       Resume the session stored in DIR\n    --snapshot [WxH]    Render one frame to stdout as ANSI and exit (default 120x36)\n    --prompt TEXT       Submit TEXT as a prompt (pair with --snapshot for a headless run)\n    --timeout SECS      Max wait for a headless prompt run (default 180)\n    --bench             Run the transcript/render benchmark and exit\n    -h, --help          Show this help",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }
    args
}

fn main() -> anyhow::Result<()> {
    let args = parse_args();
    if args.bench {
        let report = bench::run(20);
        let (full, cached) = bench::streaming(20);
        println!("{}", report.to_string());
        println!("streaming full rebuild   {:.3} ms/frame", full);
        println!("streaming cached update  {:.3} ms/frame", cached);
        return Ok(());
    }
    if args.snapshot.is_some() || args.prompt.is_some() {
        let (width, height) = args.snapshot.unwrap_or((120, 36));
        let mut app = app::App::new()?;
        if let Some(dir) = args.session {
            app.set_session_dir(dir);
        }
        if let Some(text) = args.prompt {
            app.set_prompt_text(&text);
            app.submit_now();
            let ok = app.wait_until_idle(std::time::Duration::from_secs(args.timeout_secs));
            if !ok {
                eprintln!("timed out waiting for the run to finish");
            }
        }
        let out = app.snapshot_ansi(width, height);
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(out.as_bytes())?;
        stdout.flush()?;
        return Ok(());
    }
    let mut terminal = ratatui::try_init()?;
    let _ = execute!(
        std::io::stdout(),
        EnableBracketedPaste,
        EnableMouseCapture,
        Hide
    );
    let result = (|| -> anyhow::Result<()> {
        let mut app = app::App::new()?;
        if let Some(dir) = args.session {
            app.set_session_dir(dir);
        }
        app.run(&mut terminal)
    })();
    let _ = execute!(
        std::io::stdout(),
        Show,
        DisableMouseCapture,
        DisableBracketedPaste
    );
    ratatui::restore();
    result
}
