//! Interactive and AI-friendly setup workflow (`rustxng setup`).

use std::io::{self, BufRead, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::aggregator::Searcher;
use crate::diagnostics::Readiness;
use crate::settings::{Profile, Settings};

/// Optional BYOK API providers included in the `full` profile.
const FULL_API_KEY_ENVS: &[(&str, &str)] = &[
    ("exaapi", "EXA_API_KEY"),
    ("context_dev", "CONTEXT_DEV_API_KEY"),
    ("perplexity", "PERPLEXITY_API_KEY"),
    ("linkup", "LINKUP_API_KEY"),
    ("deepseek", "DEEPSEEK_API_KEY"),
    ("tavily", "TAVILY_API_KEY"),
    ("serper", "SERPER_API_KEY"),
    ("firecrawl", "FIRECRAWL_API_KEY"),
];

#[derive(Debug, Clone)]
pub struct SetupOptions {
    pub profile: Option<Profile>,
    pub config: Option<PathBuf>,
    pub bind: Option<String>,
    pub port: Option<u16>,
    pub yes: bool,
    pub json: bool,
    pub force: bool,
}

#[derive(Debug, Serialize)]
pub struct ProfileChoiceInfo {
    pub name: &'static str,
    pub default: bool,
    pub summary: &'static str,
    pub requires_api_keys: bool,
}

#[derive(Debug, Serialize)]
pub struct OptionalApiKeyStatus {
    pub engine: &'static str,
    pub env: &'static str,
    pub configured: bool,
}

#[derive(Debug, Serialize)]
pub struct SetupCommands {
    pub serve: String,
    pub mcp: String,
    pub check_config: String,
    pub healthz: String,
    pub readyz: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_search: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SetupCommandsArgv {
    pub serve: Vec<String>,
    pub mcp: Vec<String>,
    pub check_config: Vec<String>,
    pub healthz: Vec<String>,
    pub readyz: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_search: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct SetupReport {
    pub schema_version: u32,
    pub profile: &'static str,
    pub profile_summary: &'static str,
    pub profiles: Vec<ProfileChoiceInfo>,
    pub config_path: Option<String>,
    pub config_written: bool,
    pub bind: String,
    pub port: u16,
    pub base_url: String,
    pub ready: bool,
    pub engines: usize,
    pub local_index: bool,
    pub warnings: Vec<String>,
    pub reasons: Vec<String>,
    pub optional_api_keys: Vec<OptionalApiKeyStatus>,
    pub env: serde_json::Value,
    pub commands: SetupCommands,
    pub commands_argv: SetupCommandsArgv,
    pub mcp_config: serde_json::Value,
}

fn profile_choices() -> Vec<ProfileChoiceInfo> {
    vec![
        ProfileChoiceInfo {
            name: "standard",
            default: true,
            summary: "45 keyless entries (documented API/RSS/JSON sources plus built-in docs catalog and identifier resolver). No API keys required.",
            requires_api_keys: false,
        },
        ProfileChoiceInfo {
            name: "full",
            default: false,
            summary: "All standard sources plus policy-reviewed optional BYOK API providers (Exa, Perplexity, Tavily, Serper, Firecrawl, etc.; skipped until keys are set; provider terms and billing apply).",
            requires_api_keys: false,
        },
    ]
}

fn profile_summary(profile: Profile) -> &'static str {
    match profile {
        Profile::Standard => {
            "45 keyless entries (documented API/RSS/JSON sources + local docs catalog). No API keys required."
        }
        Profile::Full => {
            "standard + policy-reviewed optional BYOK API providers (skipped until API keys are set; provider terms and billing apply)."
        }
        Profile::Clean => {
            "Local prebuilt crawl and Wikipedia dump indexes only (no external search)."
        }
    }
}

/// Parses a profile choice from interactive or piped input.
pub fn parse_profile_choice(input: &str, default: Profile) -> Result<Profile, String> {
    match input.trim().to_ascii_lowercase().as_str() {
        "" => Ok(default),
        "1" | "s" | "standard" | "default" | "normal" => Ok(Profile::Standard),
        "2" | "f" | "full" => Ok(Profile::Full),
        "3" | "c" | "clean" => Ok(Profile::Clean),
        other => Err(format!(
            "invalid choice {other:?}: enter 1/standard or 2/full (or --profile clean)"
        )),
    }
}

/// Parses a bind address matching `apply_listener` (accepts bracketed IPv6).
fn parse_bind_ip(bind: &str) -> Result<IpAddr, String> {
    let trimmed = bind.trim();
    if let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        inner
            .parse::<std::net::Ipv6Addr>()
            .map(IpAddr::V6)
            .map_err(|err| format!("invalid --bind address {bind:?}: {err}"))
    } else {
        trimmed
            .parse::<IpAddr>()
            .map_err(|err| format!("invalid --bind address {bind:?}: {err}"))
    }
}

/// Selects a profile interactively when unspecified, without blocking non-TTY callers.
pub fn resolve_profile(
    explicit: Option<Profile>,
    env_profile: Option<Profile>,
    yes: bool,
    is_tty: bool,
    stdin: &mut impl BufRead,
    prompt_out: &mut impl Write,
) -> Result<Profile, String> {
    if let Some(profile) = explicit {
        return Ok(profile);
    }
    let default = env_profile.unwrap_or(Profile::Standard);
    if yes {
        return Ok(default);
    }
    if !is_tty {
        let mut line = String::new();
        let read = stdin
            .read_line(&mut line)
            .map_err(|err| format!("failed to read profile choice from stdin: {err}"))?;
        if read == 0 {
            return Ok(default);
        }
        return parse_profile_choice(&line, default);
    }

    let _ = writeln!(prompt_out, "RustXNG setup — choose a search profile:");
    let _ = writeln!(
        prompt_out,
        "  [1] standard{} — keyless documented API/RSS/JSON sources + local docs catalog (no API keys required)",
        if default == Profile::Standard {
            " (default)"
        } else {
            ""
        }
    );
    let _ = writeln!(
        prompt_out,
        "  [2] full{}     — standard + optional BYOK API providers (Exa, Perplexity, Tavily, Serper, Firecrawl; skipped until keys are set; provider terms apply)",
        if default == Profile::Full {
            " (default)"
        } else {
            ""
        }
    );

    for attempt in 0..3 {
        let _ = write!(
            prompt_out,
            "Select profile [1=standard, 2=full] (default: {}): ",
            default.name()
        );
        let _ = prompt_out.flush();
        let mut line = String::new();
        let read = stdin
            .read_line(&mut line)
            .map_err(|err| format!("failed to read profile choice: {err}"))?;
        if read == 0 {
            return Ok(default);
        }
        match parse_profile_choice(&line, default) {
            Ok(profile) => return Ok(profile),
            Err(err) if attempt < 2 => {
                let _ = writeln!(prompt_out, "{err}");
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("loop returns on third attempt")
}

/// Renders a minimal operator override TOML file for `rustxng setup --config`.
pub fn render_starter_config(profile: Profile, bind: &str, port: u16) -> String {
    let bind_toml = toml::Value::String(bind.to_owned()).to_string();
    let mut out = format!(
        "# RustXNG operator configuration generated by `rustxng setup`.\n\
         # Start with: rustxng --profile {profile_name} --config <this-file> --bind {bind} --port {port}\n\
         # Or set RUSTXNG_PROFILE={profile_name} and SEARXNG_SETTINGS_PATH=<this-file>.\n\n\
         [server]\n\
         bind_address = {bind_toml}\n\
         port = {port}\n",
        profile_name = profile.name(),
    );
    if profile == Profile::Full {
        out.push_str(
            "\n# Optional BYOK API keys for the `full` profile (set as environment variables;\n\
             # providers without a key are skipped at startup; see docs/PROVIDERS.md):\n\
             #   EXA_API_KEY, CONTEXT_DEV_API_KEY, PERPLEXITY_API_KEY, LINKUP_API_KEY,\n\
             #   DEEPSEEK_API_KEY, TAVILY_API_KEY, SERPER_API_KEY, FIRECRAWL_API_KEY\n",
        );
    }
    out
}

/// Writes and validates a temporary TOML config; caller persists only after full init succeeds.
fn stage_and_validate_config(
    path: &Path,
    profile: Profile,
    content: &str,
    force: bool,
) -> Result<(tempfile::NamedTempFile, Settings), String> {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if !ext.eq_ignore_ascii_case("toml") {
            return Err(format!(
                "unsupported config extension '.{ext}' for {} (setup writes TOML; use a .toml path)",
                path.display()
            ));
        }
    }
    if path.exists() && !force {
        return Err(format!(
            "config file {} already exists (pass --force to overwrite)",
            path.display()
        ));
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)
        .map_err(|err| format!("could not create directory {}: {err}", parent.display()))?;

    let mut tmp = tempfile::Builder::new()
        .prefix(".rustxng-setup-")
        .suffix(".toml")
        .tempfile_in(parent)
        .map_err(|err| {
            format!(
                "could not create temp config in {}: {err}",
                parent.display()
            )
        })?;
    tmp.write_all(content.as_bytes())
        .and_then(|()| tmp.flush())
        .map_err(|err| format!("could not write temp config: {err}"))?;

    // Validate the merged profile + generated TOML before touching the target path.
    let validated =
        Settings::load_profile(Some(tmp.path()), profile).map_err(|err| err.to_string())?;
    Ok((tmp, validated))
}

fn persist_staged_config(
    tmp: tempfile::NamedTempFile,
    path: &Path,
    force: bool,
) -> Result<(), String> {
    if force {
        tmp.persist(path).map_err(|err| {
            format!(
                "could not replace config file {}: {}",
                path.display(),
                err.error
            )
        })?;
    } else {
        tmp.persist_noclobber(path).map_err(|err| {
            if err.error.kind() == io::ErrorKind::AlreadyExists {
                format!(
                    "config file {} already exists (pass --force to overwrite)",
                    path.display()
                )
            } else {
                format!(
                    "could not persist config file {}: {}",
                    path.display(),
                    err.error
                )
            }
        })?;
    }
    Ok(())
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':'))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn join_shell(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs setup: selects profile, optionally writes a validated config, and verifies readiness.
pub fn run(
    options: SetupOptions,
    env_profile: Option<Profile>,
    is_tty: bool,
    stdin: &mut impl BufRead,
    prompt_out: &mut impl Write,
) -> Result<SetupReport, String> {
    if options.force && options.config.is_none() {
        return Err("--force requires --config <FILE>".into());
    }
    let profile = resolve_profile(
        options.profile,
        env_profile,
        options.yes,
        is_tty,
        stdin,
        prompt_out,
    )?;

    let env_config = Settings::path_from_env();
    let effective_config = options.config.as_deref().or(env_config.as_deref());

    // Resolve default bind/port before writing a new config file.
    let base_settings = Settings::load_profile(
        if options.config.is_some() {
            None
        } else {
            effective_config
        },
        profile,
    )
    .map_err(|err| err.to_string())?;
    let bind = options
        .bind
        .clone()
        .unwrap_or_else(|| base_settings.server.bind_address.clone());
    parse_bind_ip(&bind)?;
    let port = options.port.unwrap_or(base_settings.server.port);
    if port == 0 {
        return Err("invalid --port 0: choose a port between 1 and 65535".into());
    }

    let (staged_config, mut settings) = if let Some(path) = options.config.as_deref() {
        let content = render_starter_config(profile, &bind, port);
        let (tmp, validated) = stage_and_validate_config(path, profile, &content, options.force)?;
        (Some((tmp, path)), validated)
    } else {
        (
            None,
            Settings::load_profile(effective_config, profile).map_err(|err| err.to_string())?,
        )
    };

    // Apply CLI listener choices explicitly so report and commands agree even under env overrides.
    settings.server.bind_address = bind.clone();
    settings.server.port = port;
    let base_url = settings.base_url();
    let warnings = settings.warnings();
    let enabled_formats = settings.search.formats.clone();

    let searcher = Searcher::new(settings).map_err(|err| err.to_string())?;
    let mut config_written = false;
    if let Some((tmp, path)) = staged_config {
        persist_staged_config(tmp, path, options.force)?;
        config_written = true;
    }
    let index_open = searcher.local_index.is_some() || searcher.wiki_index.is_some();
    let readiness = Readiness::evaluate(
        &searcher.settings,
        searcher.registry.len(),
        Some(index_open),
    )
    .with_index_state(
        &searcher.settings,
        searcher.local_index.is_some(),
        searcher.wiki_index.is_some(),
    );

    let optional_api_keys = if profile == Profile::Full {
        FULL_API_KEY_ENVS
            .iter()
            .map(|&(engine, env)| OptionalApiKeyStatus {
                engine,
                env,
                configured: std::env::var(env).is_ok_and(|v| !v.trim().is_empty()),
            })
            .collect()
    } else {
        Vec::new()
    };

    let config_path_str = effective_config.map(|p| p.display().to_string());
    let mut mcp_args = vec![
        "mcp".to_owned(),
        "--profile".to_owned(),
        profile.name().to_owned(),
    ];
    if let Some(path) = &config_path_str {
        mcp_args.push("--config".to_owned());
        mcp_args.push(path.clone());
    }

    // Always include --bind and --port in `serve` so SEARXNG_BIND_ADDRESS/PORT cannot widen it.
    let mut serve_argv = vec![
        "rustxng".to_owned(),
        "--profile".to_owned(),
        profile.name().to_owned(),
    ];
    if let Some(path) = &config_path_str {
        serve_argv.push("--config".to_owned());
        serve_argv.push(path.clone());
    }
    serve_argv.push("--bind".to_owned());
    serve_argv.push(bind.clone());
    serve_argv.push("--port".to_owned());
    serve_argv.push(port.to_string());

    let mut mcp_argv = vec!["rustxng".to_owned()];
    mcp_argv.extend(mcp_args.iter().cloned());

    let mut check_config_argv = vec![
        "rustxng".to_owned(),
        "--check-config".to_owned(),
        "--profile".to_owned(),
        profile.name().to_owned(),
    ];
    if let Some(path) = &config_path_str {
        check_config_argv.push("--config".to_owned());
        check_config_argv.push(path.clone());
    }

    let healthz_url = format!("{base_url}/healthz");
    let readyz_url = format!("{base_url}/readyz");
    let search_url = format!("{base_url}/search");
    let healthz_argv = vec![
        "curl".to_owned(),
        "--fail".to_owned(),
        "--globoff".to_owned(),
        "--url".to_owned(),
        healthz_url,
    ];
    let readyz_argv = vec![
        "curl".to_owned(),
        "--fail".to_owned(),
        "--globoff".to_owned(),
        "--url".to_owned(),
        readyz_url,
    ];

    let probe_format = if enabled_formats.iter().any(|f| f == "json") {
        Some("json")
    } else {
        enabled_formats.first().map(String::as_str)
    };
    let verify_search_argv = probe_format.map(|fmt| {
        vec![
            "curl".to_owned(),
            "--fail".to_owned(),
            "--globoff".to_owned(),
            "--get".to_owned(),
            "--url".to_owned(),
            search_url,
            "--data-urlencode".to_owned(),
            "q=tokio runtime documentation".to_owned(),
            "-d".to_owned(),
            format!("format={fmt}"),
            "-d".to_owned(),
            "max_results=5".to_owned(),
        ]
    });

    let commands = SetupCommands {
        serve: join_shell(&serve_argv),
        mcp: join_shell(&mcp_argv),
        check_config: join_shell(&check_config_argv),
        healthz: join_shell(&healthz_argv),
        readyz: join_shell(&readyz_argv),
        verify_search: verify_search_argv.as_deref().map(join_shell),
    };
    let commands_argv = SetupCommandsArgv {
        serve: serve_argv,
        mcp: mcp_argv,
        check_config: check_config_argv,
        healthz: healthz_argv,
        readyz: readyz_argv,
        verify_search: verify_search_argv,
    };

    let mut env_map = serde_json::Map::new();
    env_map.insert(
        "RUSTXNG_PROFILE".into(),
        serde_json::Value::String(profile.name().to_owned()),
    );
    if let Some(path) = &config_path_str {
        env_map.insert(
            "SEARXNG_SETTINGS_PATH".into(),
            serde_json::Value::String(path.clone()),
        );
    }

    let mcp_config = serde_json::json!({
        "mcpServers": {
            "rustxng": {
                "command": "rustxng",
                "args": mcp_args,
            }
        }
    });

    Ok(SetupReport {
        schema_version: 1,
        profile: profile.name(),
        profile_summary: profile_summary(profile),
        profiles: profile_choices(),
        config_path: config_path_str,
        config_written,
        bind,
        port,
        base_url,
        ready: readiness.ready,
        engines: readiness.engines,
        local_index: readiness.local_index,
        warnings,
        reasons: readiness.reasons,
        optional_api_keys,
        env: serde_json::Value::Object(env_map),
        commands,
        commands_argv,
        mcp_config,
    })
}

/// Prints a concise, human- and AI-readable setup summary.
pub fn write_text_report(report: &SetupReport, out: &mut impl Write) -> io::Result<()> {
    let heading = if report.ready {
        "RustXNG setup: ready"
    } else {
        "RustXNG setup: NOT ready"
    };
    writeln!(out, "{heading}")?;
    writeln!(
        out,
        "  profile:     {} ({})",
        report.profile, report.profile_summary
    )?;
    writeln!(
        out,
        "  status:      ready={} (engines={}, local_index={})",
        report.ready, report.engines, report.local_index
    )?;
    if !report.reasons.is_empty() {
        writeln!(out, "  reasons:")?;
        for reason in &report.reasons {
            writeln!(out, "    - {reason}")?;
        }
    }
    if let Some(path) = &report.config_path {
        let state = if report.config_written {
            "written"
        } else {
            "existing"
        };
        writeln!(out, "  config:      {path} ({state})")?;
    }
    writeln!(out, "  endpoint:    {}", report.base_url)?;
    if !report.optional_api_keys.is_empty() {
        writeln!(
            out,
            "\nOptional BYOK API keys (full profile; unset providers are skipped):"
        )?;
        for item in &report.optional_api_keys {
            let status = if item.configured { "set" } else { "not set" };
            writeln!(out, "  {:<22} {:<14} [{status}]", item.env, item.engine)?;
        }
        writeln!(
            out,
            "  See docs/PROVIDERS.md for provider terms and billing."
        )?;
    }
    if !report.warnings.is_empty() {
        writeln!(out, "\nWarnings:")?;
        for warning in &report.warnings {
            writeln!(out, "  - {warning}")?;
        }
    }
    writeln!(out, "\nNext steps:")?;
    writeln!(out, "  Serve HTTP/UI: {}", report.commands.serve)?;
    writeln!(out, "  Serve MCP:     {}", report.commands.mcp)?;
    writeln!(out, "  Check config:  {}", report.commands.check_config)?;
    if let Some(verify) = &report.commands.verify_search {
        writeln!(out, "  Verify search: {verify}")?;
    }
    writeln!(
        out,
        "\nMCP client configuration:\n{}",
        serde_json::to_string_pretty(&report.mcp_config).unwrap_or_default()
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn resolves_standard_and_full_across_tty_pipe_and_yes_modes() {
        let mut err = Vec::new();
        assert_eq!(
            resolve_profile(None, None, false, false, &mut Cursor::new(b""), &mut err).unwrap(),
            Profile::Standard
        );
        assert_eq!(
            resolve_profile(
                None,
                None,
                false,
                false,
                &mut Cursor::new(b"full\n"),
                &mut err
            )
            .unwrap(),
            Profile::Full
        );
        assert_eq!(
            resolve_profile(None, None, false, true, &mut Cursor::new(b"2\n"), &mut err).unwrap(),
            Profile::Full
        );
        let prompt = String::from_utf8(err).unwrap();
        assert!(prompt.contains("[1] standard"));
        assert!(prompt.contains("[2] full"));

        let mut err2 = Vec::new();
        assert_eq!(
            resolve_profile(
                Some(Profile::Full),
                None,
                false,
                true,
                &mut Cursor::new(b""),
                &mut err2
            )
            .unwrap(),
            Profile::Full
        );
        assert!(err2.is_empty());

        let mut err3 = Vec::new();
        assert_eq!(
            resolve_profile(
                None,
                Some(Profile::Full),
                true,
                true,
                &mut Cursor::new(b""),
                &mut err3
            )
            .unwrap(),
            Profile::Full
        );
        assert!(err3.is_empty());
    }

    #[test]
    fn rejects_invalid_choice_after_retries() {
        let mut err = Vec::new();
        let res = resolve_profile(
            None,
            None,
            false,
            true,
            &mut Cursor::new(b"bogus\nnope\nstillbad\n"),
            &mut err,
        );
        assert!(res.is_err());

        let mut err2 = Vec::new();
        let recovered = resolve_profile(
            None,
            None,
            false,
            true,
            &mut Cursor::new(b"bogus\n2\n"),
            &mut err2,
        )
        .unwrap();
        assert_eq!(recovered, Profile::Full);
    }

    #[test]
    fn writes_valid_starter_config_and_guards_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("rustxng.toml");
        let mut err = Vec::new();
        let report = run(
            SetupOptions {
                profile: Some(Profile::Full),
                config: Some(config_path.clone()),
                bind: Some("127.0.0.1".into()),
                port: Some(29555),
                yes: true,
                json: true,
                force: false,
            },
            None,
            false,
            &mut Cursor::new(b""),
            &mut err,
        )
        .unwrap();

        assert_eq!(report.profile, "full");
        assert!(report.ready);
        assert!(report.config_written);
        assert_eq!(report.port, 29555);
        assert!(!report.optional_api_keys.is_empty());
        assert!(report.commands.mcp.contains("--profile full"));
        // Serve command always keeps explicit listener flags so env vars cannot widen bind.
        assert!(report.commands.serve.contains("--bind 127.0.0.1"));
        assert!(report.commands.serve.contains("--port 29555"));
        assert!(report.commands.healthz.contains("--globoff --url"));
        assert_eq!(report.commands_argv.serve[0], "rustxng");
        let written = std::fs::read_to_string(&config_path).unwrap();
        assert!(written.contains("port = 29555"));
        assert!(written.contains("EXA_API_KEY"));

        // Second run without --force refuses to overwrite existing config and preserves bytes.
        let second = run(
            SetupOptions {
                profile: Some(Profile::Standard),
                config: Some(config_path.clone()),
                bind: None,
                port: None,
                yes: true,
                json: true,
                force: false,
            },
            None,
            false,
            &mut Cursor::new(b""),
            &mut err,
        );
        assert!(second.is_err());
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), written);

        // Failed --force run (port 0) preserves original file bytes.
        let failed_force = run(
            SetupOptions {
                profile: Some(Profile::Standard),
                config: Some(config_path.clone()),
                bind: None,
                port: Some(0),
                yes: true,
                json: true,
                force: true,
            },
            None,
            false,
            &mut Cursor::new(b""),
            &mut err,
        );
        assert!(failed_force.is_err());
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), written);

        // --force overwrites cleanly when valid.
        let third = run(
            SetupOptions {
                profile: Some(Profile::Standard),
                config: Some(config_path.clone()),
                bind: Some("[::1]".into()),
                port: Some(29556),
                yes: true,
                json: true,
                force: true,
            },
            None,
            false,
            &mut Cursor::new(b""),
            &mut err,
        )
        .unwrap();
        assert_eq!(third.profile, "standard");
        assert!(third.optional_api_keys.is_empty());
        assert_eq!(third.bind, "[::1]");

        // Unsupported .yaml extension fails before touching disk.
        let yaml_path = dir.path().join("settings.yaml");
        let yaml_err = run(
            SetupOptions {
                profile: Some(Profile::Standard),
                config: Some(yaml_path.clone()),
                bind: None,
                port: None,
                yes: true,
                json: true,
                force: false,
            },
            None,
            false,
            &mut Cursor::new(b""),
            &mut err,
        );
        assert!(yaml_err.is_err());
        assert!(!yaml_path.exists());

        // --force without --config is rejected.
        let unused_force = run(
            SetupOptions {
                profile: Some(Profile::Standard),
                config: None,
                bind: None,
                port: None,
                yes: true,
                json: true,
                force: true,
            },
            None,
            false,
            &mut Cursor::new(b""),
            &mut err,
        );
        assert!(unused_force.is_err());

        // Invalid bind address fails before touching disk.
        let bad_path = dir.path().join("should-not-exist.toml");
        let bad = run(
            SetupOptions {
                profile: Some(Profile::Standard),
                config: Some(bad_path.clone()),
                bind: Some("not-an-ip".into()),
                port: None,
                yes: true,
                json: true,
                force: false,
            },
            None,
            false,
            &mut Cursor::new(b""),
            &mut err,
        );
        assert!(bad.is_err());
        assert!(!bad_path.exists());
    }

    #[test]
    fn text_report_and_shell_quoting_reflect_readiness_and_special_urls() {
        let mut err = Vec::new();
        let report = run(
            SetupOptions {
                profile: Some(Profile::Clean),
                config: None,
                bind: Some("127.0.0.1".into()),
                port: Some(29483),
                yes: true,
                json: false,
                force: false,
            },
            None,
            false,
            &mut Cursor::new(b""),
            &mut err,
        )
        .unwrap();
        let mut text = Vec::new();
        write_text_report(&report, &mut text).unwrap();
        let rendered = String::from_utf8(text).unwrap();
        if report.ready {
            assert!(rendered.contains("RustXNG setup: ready"));
        } else {
            assert!(rendered.contains("RustXNG setup: NOT ready"));
            assert!(rendered.contains("reasons:"));
        }
        assert_eq!(
            shell_quote("https://a'b.example/search"),
            "'https://a'\\''b.example/search'"
        );
    }
}
