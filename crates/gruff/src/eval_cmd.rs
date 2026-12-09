//! `gruff eval`: the partial evaluator on the command line (`constants`, `simulate`), over a
//! workspace loaded like `gruff mcp` loads it.

use std::path::PathBuf;
use std::process::ExitCode;

use gsc_lsp::project::{Project, Settings};
use gsc_sema::Workspace;

use crate::common;

/// Arguments of `gruff eval`.
#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(clap::Subcommand)]
pub enum Command {
    /// Constant propagation over one function: the value of each assignment when the code
    /// alone decides it, and the timing of loops with known waits.
    Constants {
        #[command(flatten)]
        target: Target,
        /// Server frame length in seconds, for rounding waits and `waitframe` (default 0.05).
        #[arg(long, default_value_t = 0.05)]
        frame_s: f64,
    },
    /// Run one function on a virtual clock and print the report (outcome, time, trace,
    /// unknowns). See docs/eval.md for the request keys.
    Simulate {
        #[command(flatten)]
        target: Target,
        /// The request as JSON (`{"args": [3], "players": 4, "dvars": {...}}`), or `@file`.
        #[arg(long)]
        inputs: Option<String>,
        /// Defaults mode (`"defaults": true`): unset game fields read undefined, unknown
        /// conditions take the false branch, calls that stop inside are abandoned; the report
        /// lists each such assumption.
        #[arg(long)]
        defaults: bool,
    },
}

/// The function and the workspace it lives in.
#[derive(clap::Args)]
pub struct Target {
    /// `name` or `ns::name`.
    pub name: String,
    /// When several files define it: the file path or its end (`zm/zm_perks.gsc`).
    #[arg(long)]
    pub file: Option<String>,
    /// Workspace folders (default: the working directory).
    #[arg(long = "folder", value_name = "DIR")]
    pub folders: Vec<PathBuf>,
    /// Game id or alias (`t7`, `bo3`...); default: gruff.toml, else detected from the folder.
    #[arg(long)]
    pub game: Option<String>,
    /// The gruff-data directory (default: `$GRUFF_DATA` or `$GSC_DATA`, else a
    /// `gruff-data` or `gsc-data` folder found upwards).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// A library root: game scripts the function may call (repeatable).
    #[arg(long = "library", value_name = "DIR")]
    pub library: Vec<PathBuf>,
    /// `retail` or `community`.
    #[arg(long)]
    pub mode: Option<String>,
    /// A hash package (file or directory) naming the game's hashed identifiers (repeatable).
    #[arg(long = "hash-package", value_name = "PATH")]
    pub hash_packages: Vec<PathBuf>,
}

fn absolute(p: &PathBuf) -> String {
    std::path::absolute(p)
        .unwrap_or_else(|_| p.clone())
        .display()
        .to_string()
}

fn workspace(t: &Target) -> Workspace {
    let folders: Vec<PathBuf> = if t.folders.is_empty() {
        vec![std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))]
    } else {
        t.folders
            .iter()
            .map(|f| PathBuf::from(absolute(f)))
            .collect()
    };
    let settings = Settings {
        game: t.game.clone(),
        data_dir: t.data_dir.as_ref().map(|d| d.display().to_string()),
        library_roots: t.library.iter().map(absolute).collect(),
        mode: t.mode.clone(),
        hash_packages: t.hash_packages.iter().map(absolute).collect(),
    };
    let project = Project::resolve(&settings, &folders);
    let mut ws = project.workspace();
    let report = ws.load();
    for e in report.errors.iter().take(5) {
        eprintln!("warning: {e}");
    }
    ws
}

/// The request JSON: inline, or `@path`.
fn request(inputs: Option<&str>) -> Result<serde_json::Value, String> {
    let Some(text) = inputs.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(serde_json::Value::Null);
    };
    let text = match text.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?,
        None => text.to_owned(),
    };
    serde_json::from_str(&text).map_err(|e| format!("--inputs is not valid JSON: {e}"))
}

fn run_inner(args: &Args) -> Result<ExitCode, String> {
    match &args.command {
        Command::Constants { target: t, frame_s } => {
            if !(frame_s.is_finite() && *frame_s > 0.0) {
                return Err("--frame-s must be a positive number of seconds".to_owned());
            }
            let ws = workspace(t);
            let def = gsc_eval::find_function(&ws, &t.name, t.file.as_deref())?;
            print!(
                "{}",
                gsc_eval::constants_with_frame(&ws, def, *frame_s).to_text()
            );
        }
        Command::Simulate {
            target,
            inputs,
            defaults,
        } => {
            // Parse the request before loading: a typo fails fast.
            let mut j = request(inputs.as_deref())?;
            if *defaults {
                if j.is_null() {
                    j = serde_json::json!({});
                }
                match j.as_object_mut() {
                    Some(m) => {
                        m.insert("defaults".to_owned(), serde_json::Value::Bool(true));
                    }
                    None => return Err("--inputs must be a JSON object".to_owned()),
                }
            }
            let ws = workspace(target);
            let def = gsc_eval::find_function(&ws, &target.name, target.file.as_deref())?;
            let req = gsc_eval::SimRequest::from_json(&ws, def, &j)?;
            print!("{}", gsc_eval::simulate(&ws, &req).to_text_in(&ws));
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn run(args: Args) -> ExitCode {
    common::run(|| run_inner(&args))
}
