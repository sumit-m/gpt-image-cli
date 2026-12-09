//! Commands and flags, imagine's interface where the backend allows.
//! `--flag value` or `--flag=value`; loose words are the prompt.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use serde_json::{json, Value};

use crate::auth::login;
use crate::client::CodexClient;
use crate::config::{self, Overrides, Settings};
use crate::doctor;
use crate::errors::{Error, Result};
use crate::media::files::{self, Source, MAX_SOURCE_BYTES};
use crate::media::image::{self, ImageRequest, Usage};
use crate::models::{self, Model, IMAGE_COUNT_MAX};
use crate::output::{self, Record, Status};
use crate::presets::{self, Preset};
use crate::quota;

pub const HELP: &str =
    "gpt-image: OpenAI images from the terminal, on your ChatGPT plan (Codex's image tool)

Commands:
  gpt-image generate <prompt> [--image <path|url> ...] [opts]
                                              (gen) images; with --image, from those images
  gpt-image models [--json]                   models, aspects and sizes (models.ini)
  gpt-image quota [--json] [--count <n> --ref-count <n>]
  gpt-image doctor [--offline] [--live] [--json]
  gpt-image login [--no-browser]              device-code sign-in (works on a server)
  gpt-image logout
  gpt-image whoami [--json]                   (account)
  gpt-image version                           (-v, --version)

Options for generate:
  --prompt <text>  --model <id|name>  --aspect <a>  --background <opaque|transparent>
  --count <1-10>  --image <path|url> (repeat, up to 5; name them <IMAGE_0>...)
  --output <path>  --preset <name>
Global: --verbose  --timeout <s>  --proxy <url>  --base-url <url>

--output: a folder gets the files plus a .json sidecar each; a file path keeps its name.
Without --output the files go to the current folder.
--json: one object on stdout instead, {\"items\": [{\"path\", \"sidecar\"}], \"cost\": <usd>};
errors as {\"error\": {...}} on stderr.";

#[derive(Debug, Default)]
pub struct Parsed {
    pub words: Vec<String>,
    values: HashMap<String, Vec<String>>,
    flags: Vec<String>,
}

impl Parsed {
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|v| v.last())
            .map(String::as_str)
    }
    pub fn all(&self, name: &str) -> Vec<String> {
        self.values.get(name).cloned().unwrap_or_default()
    }
    pub fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }
}

const GLOBAL_VALUES: [&str; 3] = ["--timeout", "--proxy", "--base-url"];

/// Splits `args` into words, value options and boolean flags; anything not
/// in `values` or `flags` (or the global options) is a usage error. A flag
/// never takes the next word as a value.
pub fn parse(args: &[String], values: &[&str], flags: &[&str]) -> Result<Parsed> {
    let mut parsed = Parsed::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        if !arg.starts_with("--") || arg == "--" {
            parsed.words.push(arg.clone());
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_string(), Some(value.to_string())),
            None => (arg.clone(), None),
        };
        if flags.contains(&name.as_str()) || name == "--verbose" {
            parsed.flags.push(name);
            continue;
        }
        if !values.contains(&name.as_str()) && !GLOBAL_VALUES.contains(&name.as_str()) {
            return Err(Error::usage(format!("Unknown option {name}."))
                .hint("Run `gpt-image help` to list commands and options."));
        }
        let value = match inline {
            Some(value) => value,
            None => {
                let value = args
                    .get(index)
                    .filter(|next| !next.starts_with("--"))
                    .ok_or_else(|| Error::usage(format!("{name} needs a value.")))?;
                index += 1;
                value.clone()
            }
        };
        parsed.values.entry(name).or_default().push(value);
    }
    Ok(parsed)
}

fn overrides(parsed: &Parsed) -> Overrides {
    Overrides {
        base_url: parsed.value("--base-url").map(str::to_string),
        timeout: parsed.value("--timeout").map(str::to_string),
        proxy: parsed.value("--proxy").map(str::to_string),
        verbose: parsed.flag("--verbose"),
    }
}

fn number<T: std::str::FromStr>(parsed: &Parsed, name: &str) -> Result<Option<T>> {
    parsed
        .value(name)
        .map(|v| {
            v.trim()
                .parse::<T>()
                .map_err(|_| Error::usage(format!("{name} must be a whole number, got {v:?}.")))
        })
        .transpose()
}

fn load_models(settings: &Settings) -> Result<Vec<Model>> {
    let text = std::fs::read_to_string(settings.models_path()).unwrap_or_default();
    let models = models::parse(&text);
    if models.is_empty() {
        return Err(Error::general(format!(
            "No models found: put models.ini next to gpt-image ({}).",
            settings.home.display()
        )));
    }
    Ok(models)
}

fn load_preset(settings: &Settings, parsed: &Parsed) -> Result<Preset> {
    let Some(name) = parsed.value("--preset") else {
        return Ok(Preset::default());
    };
    let text = std::fs::read_to_string(settings.presets_path()).unwrap_or_default();
    presets::find(&text, name)
        .ok_or_else(|| Error::usage(format!("No preset named {name:?} in presets.ini.")))
}

fn pick(listed: &[String], found: Option<&str>, wanted: &str, what: &str) -> Result<String> {
    found.map(str::to_string).ok_or_else(|| {
        Error::usage(format!("Invalid {what} {wanted:?}."))
            .hint(format!("Choose from: {}", listed.join(", ")))
    })
}

#[derive(Debug)]
struct Resolved<'a> {
    model: &'a Model,
    prompt: String,
    /// Asked for, or None to follow the first source image.
    aspect: Option<String>,
    resolution: Option<String>,
    background: String,
}

/// Flag ▸ preset ▸ the model's `models.ini` default. With `--image` and no
/// aspect asked, the aspect follows the first image (`aspect` None here).
fn resolve<'a>(
    models: &'a [Model],
    parsed: &Parsed,
    preset: &Preset,
    default_model: &str,
    from_images: bool,
) -> Result<Resolved<'a>> {
    let wanted = parsed
        .value("--model")
        .or(preset.model_id.as_deref())
        .unwrap_or(default_model);
    let model = models::find(models, wanted).ok_or_else(|| {
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        Error::usage(format!("Unknown model {wanted:?}."))
            .hint(format!("Choose from: {}", ids.join(", ")))
    })?;
    let words = (!parsed.words.is_empty()).then(|| parsed.words.join(" "));
    let command_prompt = parsed.value("--prompt").map(str::to_string).or(words);
    let prompt = presets::join_prompt(command_prompt.as_deref(), preset.prompt.as_deref())
        .unwrap_or_default();
    let aspect = match parsed.value("--aspect").or(preset.aspect_ratio.as_deref()) {
        Some(wanted) => Some(pick(
            &model.aspects,
            model.aspect(wanted),
            wanted,
            "aspect ratio",
        )?),
        None if from_images => None,
        None => model.aspect_default.clone(),
    };
    let background = match parsed
        .value("--background")
        .or(preset.background.as_deref())
    {
        Some(wanted) => pick(
            &model.backgrounds,
            model.background(wanted),
            wanted,
            "background",
        )?,
        None => model
            .background_default
            .clone()
            .unwrap_or_else(|| "opaque".into()),
    };
    Ok(Resolved {
        model,
        prompt,
        aspect,
        resolution: model.res_default.clone(),
        background,
    })
}

/// The aspect label and size to ask for; None for `auto`.
fn size_for(resolved: &Resolved, aspect: &str) -> Result<Option<(String, (u32, u32))>> {
    if aspect.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    let res = resolved.resolution.as_deref().unwrap_or_default();
    resolved
        .model
        .size_of(res, aspect)
        .map(|size| Some((aspect.to_string(), size)))
        .ok_or_else(|| {
            Error::usage(format!("models.ini lists no size for {aspect} at {res}."))
                .hint("Add it to aspect_size_<res>, or pick another --aspect.")
        })
}

/// `generate`: from text (`images/generations`) or `--image` sources
/// (`images/edits`). Each image is its own request, saved as it lands.
fn run_image(args: &[String]) -> Result<i32> {
    let parsed = parse(
        args,
        &[
            "--prompt",
            "--model",
            "--aspect",
            "--background",
            "--output",
            "--preset",
            "--count",
            "--image",
        ],
        &["--json"],
    )?;
    let settings = config::load(&overrides(&parsed));
    let models = load_models(&settings)?;
    let preset = load_preset(&settings, &parsed)?;
    let names = parsed.all("--image");
    let resolved = resolve(
        &models,
        &parsed,
        &preset,
        &settings.model,
        !names.is_empty(),
    )?;
    if resolved.prompt.trim().is_empty() {
        return Err(Error::usage("Empty prompt.").hint(if names.is_empty() {
            "Describe the image: gpt-image generate \"a red fox\""
        } else {
            "Describe the change: gpt-image generate --image photo.png \"make it night\""
        }));
    }
    let max_refs = resolved.model.max_refs.unwrap_or(5) as usize;
    if names.len() > max_refs {
        return Err(Error::usage(format!(
            "{} takes up to {max_refs} images; got {}.",
            resolved.model.display,
            names.len()
        )));
    }
    let count = number::<u32>(&parsed, "--count")?.unwrap_or(1);
    if !(1..=IMAGE_COUNT_MAX).contains(&count) {
        return Err(Error::usage(format!(
            "--count must be 1-{IMAGE_COUNT_MAX}, got {count}."
        )));
    }
    let client = CodexClient::new(&settings)?;
    let sources: Vec<Source> = names
        .iter()
        .map(|name| files::read_source(name, &|url| client.fetch(url, MAX_SOURCE_BYTES)))
        .collect::<Result<_>>()?;
    let aspect = match (&resolved.aspect, sources.first().and_then(Source::size)) {
        (Some(aspect), _) => aspect.clone(),
        (None, Some((w, h))) => resolved
            .model
            .nearest_aspect(w, h)
            .unwrap_or("auto")
            .to_string(),
        (None, None) => "auto".to_string(),
    };
    let request = ImageRequest {
        prompt: resolved.prompt.clone(),
        model: resolved.model.id.clone(),
        size: size_for(&resolved, &aspect)?,
        background: resolved.background.clone(),
    };
    let out = parsed
        .value("--output")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let kind = if sources.is_empty() {
        "generate"
    } else {
        "edit"
    };
    let source_names: Vec<&str> = sources.iter().map(|s| s.name.as_str()).collect();

    let started = Instant::now();
    let mut status = Status::new();
    let mut usage = Usage::default();
    let mut lines = Vec::new();
    let mut items = Vec::new();
    let mut first_size = None;
    let mut first_quality = None;
    for index in 0..count {
        status.update(&format!("Generating image {}/{count}...", index + 1));
        let created_at = SystemTime::now();
        let one = Instant::now();
        let made = image::create(&client, &request, &sources);
        status.finish();
        let (result, headers) = match made {
            Ok(made) => made,
            Err(error) if !items.is_empty() => {
                eprintln!(
                    "warning: image {} of {count} failed: {}",
                    index + 1,
                    error.message
                );
                break;
            }
            Err(error) => return Err(error),
        };
        let _ = quota::remember_limits(&settings, &headers);
        usage.add(&result.usage);
        let ext = files::sniff(&result.bytes).map_or("png", |(_, ext)| ext);
        let number = (count > 1).then_some(index as usize + 1);
        let target = files::target_path(
            &out,
            &format!("{}.{ext}", files::random_uuid()),
            ext,
            number,
        );
        let path = files::save_bytes(&target, &result.bytes)?;
        let size = imagesize::blob_size(&result.bytes)
            .ok()
            .map(|s| (s.width, s.height));
        if let (Some((_, (w, h))), Some(got)) = (&request.size, size) {
            if got != (*w as usize, *h as usize) {
                eprintln!("warning: asked {w}x{h}, got {}x{}", got.0, got.1);
            }
        }
        let mut extra = vec![
            ("quality", json!(result.quality)),
            (
                "background",
                json!(result
                    .background
                    .clone()
                    .unwrap_or_else(|| request.background.clone())),
            ),
            ("output_tokens", json!(result.usage.output_tokens)),
        ];
        if !source_names.is_empty() {
            extra.push(("sources", json!(source_names)));
        }
        let record = Record {
            prompt: &request.prompt,
            model_id: &request.model,
            aspect_ratio: Some(aspect.as_str()),
            resolution: resolved.resolution.as_deref(),
            size,
            kind,
            duration_sec: one.elapsed().as_secs_f64(),
            created_at,
            extra,
        };
        items.push(save_sidecar(&path, &record)?);
        lines.push(output::saved_line(&path));
        if items.len() == 1 {
            first_size = size;
            first_quality = result.quality.clone();
        }
    }
    let report = Report {
        model_line: output::model_line(
            &request.model,
            Some(&aspect),
            first_size,
            first_quality.as_deref(),
            started.elapsed().as_secs_f64(),
        ),
        cost: quota::cost(&usage),
        lines,
        items,
    };
    report.print(parsed.flag("--json"));
    Ok(0)
}

/// What `generate` made: the human lines, or with `--json` one object on
/// stdout, `{"items": [{"path", "sidecar"}], "cost": <usd>}`; the sidecar
/// file holds everything else.
struct Report {
    model_line: String,
    cost: f64,
    lines: Vec<String>,
    items: Vec<Value>,
}

impl Report {
    fn json(&self) -> Value {
        json!({ "items": self.items, "cost": self.cost })
    }

    fn print(self, as_json: bool) {
        if as_json {
            println!("{}", self.json());
            return;
        }
        println!("{}", self.model_line);
        println!("{}", output::cost_line(self.cost));
        for line in self.lines {
            println!("{line}");
        }
    }
}

fn save_sidecar(media: &Path, record: &Record) -> Result<Value> {
    let sidecar = files::sidecar_path(media);
    let text = serde_json::to_string_pretty(&output::sidecar(media, record)).unwrap_or_default();
    files::save_bytes(&sidecar, text.as_bytes())?;
    Ok(json!({ "path": media, "sidecar": sidecar }))
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn run_models(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &["--json"])?;
    let settings = config::load(&overrides(&parsed));
    let listed = load_models(&settings)?;
    if parsed.flag("--json") {
        println!("{}", pretty(&listed.iter().map(Model::to_json).collect()));
    } else {
        for model in &listed {
            println!("{}", model.line());
        }
    }
    Ok(0)
}

fn run_quota(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &["--count", "--ref-count"], &["--json"])?;
    let settings = config::load(&overrides(&parsed));
    let codex = match CodexClient::new(&settings).and_then(|client| quota::codex_limits(&client)) {
        Ok(limits) => limits,
        Err(error) if error.is_auth() => return Err(error),
        Err(error) => {
            eprintln!("warning: Codex limits unavailable: {}", error.message);
            Value::Null
        }
    };
    let mut summary = json!({
        "image_limit": quota::image_limit(&settings, crate::auth::tokens::now_secs()),
        "codex_limits": codex,
    });
    if let Some(count) = number::<u32>(&parsed, "--count")? {
        let references = number::<u32>(&parsed, "--ref-count")?.unwrap_or(0);
        summary["estimate"] = json!({
            "count": count,
            "references": references,
            "cost": quota::estimate(count, references),
        });
    }
    if parsed.flag("--json") {
        println!("{}", pretty(&summary));
    } else {
        println!("{}", quota::format_text(&summary));
    }
    Ok(0)
}

fn run_doctor(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &["--offline", "--live", "--json"])?;
    let settings = config::load(&overrides(&parsed));
    let report = doctor::run_doctor(&settings, !parsed.flag("--offline"), parsed.flag("--live"))?;
    if parsed.flag("--json") {
        println!("{}", pretty(&report.to_json()));
    } else {
        println!("{}", report.to_text());
    }
    Ok(report.exit_code())
}

fn who(account: &Value) -> String {
    let email = account["email"].as_str().unwrap_or_default();
    let plan = account["plan"].as_str().unwrap_or_default();
    match (email.is_empty(), plan.is_empty()) {
        (false, false) => format!("{email} ({plan})"),
        (false, true) => email.to_string(),
        (true, false) => format!("a ChatGPT {plan} account"),
        (true, true) => "a ChatGPT account".to_string(),
    }
}

fn run_login(args: &[String]) -> Result<i32> {
    // --no-browser is imagine's flag; the device sign-in never opens one.
    let parsed = parse(args, &[], &["--no-browser"])?;
    let settings = config::load(&overrides(&parsed));
    let result = login::do_login(&settings)?;
    println!(
        "Signed in as {}. Saved in {}",
        who(&result["account"]),
        settings.config_path().display()
    );
    Ok(0)
}

fn run_logout(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &[])?;
    let settings = config::load(&overrides(&parsed));
    let result = login::do_logout(&settings)?;
    println!(
        "{}",
        if result["removed"] == true {
            "Signed out."
        } else {
            "Not signed in."
        }
    );
    Ok(0)
}

fn run_whoami(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &["--json"])?;
    let settings = config::load(&overrides(&parsed));
    let status = login::do_status(&settings)?;
    if parsed.flag("--json") {
        println!("{}", pretty(&status));
        return Ok(0);
    }
    if status["logged_in"] != true {
        return Err(Error::auth("Not signed in.")
            .hint("Run `gpt-image login` with a ChatGPT Plus or Pro account."));
    }
    let until = match (
        status["expires_at"].as_str(),
        status["expires_in_seconds"].as_u64(),
    ) {
        (Some(at), Some(0)) => format!("token expired {at} (refreshed on the next request)"),
        (Some(at), _) => format!("token valid until {at}"),
        _ => "token expiry checked on use".to_string(),
    };
    println!(
        "Signed in to ChatGPT as {}; {until}",
        who(&status["account"])
    );
    if let Some(error) = status["last_auth_error"]["message"].as_str() {
        println!("Last sign-in error: {error}");
    }
    Ok(0)
}

pub fn wants_json(args: &[String]) -> bool {
    args.iter().any(|a| a == "--json")
}

/// Global options may come before the command (`gpt-image --verbose gen …`);
/// they are moved after it so each command's parser sees them.
fn command_first(args: &[String]) -> Vec<String> {
    let mut leading = Vec::new();
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        let name = arg.split_once('=').map_or(arg.as_str(), |(name, _)| name);
        if name == "--verbose" {
            leading.push(arg.clone());
            index += 1;
        } else if GLOBAL_VALUES.contains(&name) {
            let takes_next = !arg.contains('=') && index + 1 < args.len();
            let end = index + 1 + usize::from(takes_next);
            leading.extend_from_slice(&args[index..end]);
            index = end;
        } else {
            break;
        }
    }
    let mut ordered: Vec<String> = args[index..].to_vec();
    if ordered.is_empty() {
        return leading;
    }
    ordered.splice(1..1, leading);
    ordered
}

pub fn run(args: &[String]) -> Result<i32> {
    let args = command_first(args);
    let Some((command, rest)) = args.split_first() else {
        println!("{HELP}");
        return Ok(0);
    };
    match command.as_str() {
        "generate" | "gen" => run_image(rest),
        "models" => run_models(rest),
        "quota" => run_quota(rest),
        "doctor" => run_doctor(rest),
        "login" => run_login(rest),
        "logout" => run_logout(rest),
        "whoami" | "account" => run_whoami(rest),
        "version" | "-v" | "--version" => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "help" | "-h" | "--help" => {
            println!("{HELP}");
            Ok(0)
        }
        other => Err(Error::usage(format!("Unknown command: {other:?}."))
            .hint("Run `gpt-image help` to list all commands.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| s.to_string()).collect()
    }

    const MODELS: &str = include_str!("../models.ini");

    #[test]
    fn json_report_names_the_files_and_the_cost() {
        let dir = std::env::temp_dir().join(format!("gpt-image-report-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let media = dir.join("fox.png");
        let record = Record {
            prompt: "a fox",
            model_id: "gpt-image-2",
            aspect_ratio: Some("1:1"),
            resolution: Some("1.5MP"),
            size: Some((1254, 1254)),
            kind: "generate",
            duration_sec: 14.0,
            created_at: SystemTime::UNIX_EPOCH,
            extra: Vec::new(),
        };
        let item = save_sidecar(&media, &record).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("fox.json")).unwrap()).unwrap();
        assert_eq!(written["model_id"], "gpt-image-2");
        let report = Report {
            model_line: String::new(),
            cost: 0.0104,
            lines: Vec::new(),
            items: vec![item],
        }
        .json();
        assert_eq!(
            report,
            json!({"items": [{"path": media, "sidecar": dir.join("fox.json")}], "cost": 0.0104})
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn json_is_a_flag_that_never_takes_the_prompt() {
        let parsed = parse(
            &args(&["--json", "a", "fox", "--aspect=16:9"]),
            &["--aspect"],
            &["--json"],
        )
        .unwrap();
        assert!(parsed.flag("--json"));
        assert_eq!(parsed.words, ["a", "fox"]);
        assert_eq!(
            parse(&args(&["--res", "2K"]), &[], &[])
                .unwrap_err()
                .message,
            "Unknown option --res."
        );
        assert_eq!(
            command_first(&args(&["--verbose", "--timeout", "9", "gen", "fox"])),
            args(&["gen", "--verbose", "--timeout", "9", "fox"])
        );
    }

    #[test]
    fn settings_resolve_flag_then_preset_then_ini_default() {
        let models = models::parse(MODELS);
        let parsed = parse(
            &args(&["a", "fox", "--aspect", "16:9"]),
            &["--aspect", "--background"],
            &[],
        )
        .unwrap();
        let preset = Preset {
            background: Some("transparent".into()),
            prompt: Some("flat".into()),
            ..Preset::default()
        };
        let resolved = resolve(&models, &parsed, &preset, "gpt-image-2", false).unwrap();
        assert_eq!(resolved.prompt, "a fox, flat");
        assert_eq!(resolved.aspect.as_deref(), Some("16:9"));
        assert_eq!(resolved.background, "transparent");
        assert_eq!(
            size_for(&resolved, "16:9").unwrap(),
            Some(("16:9".into(), (1672, 941)))
        );
        assert_eq!(size_for(&resolved, "auto").unwrap(), None);
        let none = parse(&[], &[], &[]).unwrap();
        let plain = resolve(&models, &none, &Preset::default(), "GPT Image 2", false).unwrap();
        assert_eq!(
            (plain.aspect.as_deref(), plain.background.as_str()),
            (Some("auto"), "opaque")
        );
        let from_images = resolve(&models, &none, &Preset::default(), "gpt-image-2", true).unwrap();
        assert_eq!(from_images.aspect, None);
        let bad = parse(&args(&["--aspect", "21:9"]), &["--aspect"], &[]).unwrap();
        let error = resolve(&models, &bad, &Preset::default(), "gpt-image-2", false).unwrap_err();
        assert_eq!(
            error.hint.as_deref(),
            Some("Choose from: 2:3, 3:2, 4:3, 3:4, 1:1, 9:16, 16:9, auto")
        );
        let bg = parse(&args(&["--background", "auto"]), &["--background"], &[]).unwrap();
        assert!(resolve(&models, &bg, &Preset::default(), "gpt-image-2", false).is_err());
    }

    #[test]
    fn usage_errors_exit_2_before_any_request() {
        let error = run(&args(&["fly"])).unwrap_err();
        assert_eq!(error.exit_code, crate::errors::ExitCode::Usage);
        assert!(wants_json(&args(&["gen", "x", "--json"])));
    }
}
