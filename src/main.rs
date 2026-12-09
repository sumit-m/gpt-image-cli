//! gpt-image: OpenAI gpt-image-2 images on a ChatGPT plan, through the image
//! endpoints Codex uses, with imagine's commands, flags, sidecars and
//! `--json` contract.

mod auth;
mod cli;
mod client;
mod config;
mod doctor;
mod errors;
mod fsutil;
mod ini;
mod media;
mod models;
mod output;
mod presets;
mod quota;
mod transport;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::run(&args) {
        Ok(code) => std::process::ExitCode::from(code as u8),
        Err(error) => {
            output::render_error(&error, cli::wants_json(&args));
            std::process::ExitCode::from(error.exit_code as u8)
        }
    }
}
