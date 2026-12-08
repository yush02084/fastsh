use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde_json::{json, Map, Value};

static INSTALL_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    Ok(())
}

fn atomic_write_text(path: &Path, content: &str) -> Result<(), String> {
    ensure_parent_dir(path)?;
    let seq = INSTALL_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "{}.tmp.{}.{seq}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("config"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let write_res = File::create(&tmp_path).and_then(|mut f| {
        f.write_all(content.as_bytes())?;
        f.flush()
    });
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("write error: {e}"));
    }
    if fs::rename(&tmp_path, path).is_err() {
        let _ = fs::remove_file(path);
        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("write error: {e}"));
        }
    }
    Ok(())
}

fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{FEFF}').unwrap_or(s)
}

#[derive(Debug, Clone)]
pub struct HomePaths {
    pub user_profile: PathBuf,
    pub appdata: PathBuf,
    pub local_appdata: PathBuf,
}

impl HomePaths {
    pub fn from_env() -> Result<Self, String> {
        let user_profile = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .ok_or_else(|| "cannot determine USERPROFILE".to_string())?;
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_profile.join("AppData").join("Roaming"));
        let local_appdata = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_profile.join("AppData").join("Local"));
        Ok(Self {
            user_profile,
            appdata,
            local_appdata,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigKind {
    JsonMcpServers,
    CodexToml,
}

#[derive(Debug, Clone)]
struct AgentTarget {
    name: &'static str,
    config_path: PathBuf,
    detected: bool,
    kind: ConfigKind,
}

fn detect_t3_antigravity_dirs(homes: &HomePaths) -> Vec<PathBuf> {
    let base = homes
        .user_profile
        .join(".t3")
        .join("userdata")
        .join("providers")
        .join("antigravity");
    let Ok(entries) = fs::read_dir(base) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("config").is_dir() || p.join("antigravity-acp").is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn detect_targets(homes: &HomePaths) -> Vec<AgentTarget> {
    let mut targets = Vec::new();

    // 1. Antigravity (supports both App ~/.gemini/config/mcp_config.json and IDE ~/.gemini/antigravity/mcp_config.json)
    let agy_cfg_dir = homes.user_profile.join(".gemini").join("config");
    let agy_cfg_file = agy_cfg_dir.join("mcp_config.json");
    let agy_ide_dir = homes.user_profile.join(".gemini").join("antigravity");
    let agy_ide_file = agy_ide_dir.join("mcp_config.json");

    if agy_cfg_file.is_file() || (agy_cfg_dir.is_dir() && !agy_ide_dir.is_dir()) {
        targets.push(AgentTarget {
            name: "Antigravity",
            config_path: agy_cfg_file,
            detected: true,
            kind: ConfigKind::JsonMcpServers,
        });
        if agy_ide_file.is_file() {
            targets.push(AgentTarget {
                name: "Antigravity IDE",
                config_path: agy_ide_file,
                detected: true,
                kind: ConfigKind::JsonMcpServers,
            });
        }
    } else {
        targets.push(AgentTarget {
            name: "Antigravity",
            config_path: agy_ide_file.clone(),
            detected: agy_ide_file.is_file() || agy_ide_dir.is_dir(),
            kind: ConfigKind::JsonMcpServers,
        });
    }

    // 2. Claude Code (%USERPROFILE%\.claude.json — file-only detection)
    let claude_code = homes.user_profile.join(".claude.json");
    targets.push(AgentTarget {
        name: "Claude Code",
        detected: claude_code.is_file(),
        config_path: claude_code,
        kind: ConfigKind::JsonMcpServers,
    });

    // 3. Claude Desktop (%APPDATA%\Claude\claude_desktop_config.json)
    let claude_desktop_dir = homes.appdata.join("Claude");
    let claude_desktop = claude_desktop_dir.join("claude_desktop_config.json");
    targets.push(AgentTarget {
        name: "Claude Desktop",
        detected: claude_desktop.is_file() || claude_desktop_dir.is_dir(),
        config_path: claude_desktop,
        kind: ConfigKind::JsonMcpServers,
    });

    // 4. Cursor (%USERPROFILE%\.cursor\mcp.json)
    let cursor_dir = homes.user_profile.join(".cursor");
    let cursor_cfg = cursor_dir.join("mcp.json");
    targets.push(AgentTarget {
        name: "Cursor",
        detected: cursor_cfg.is_file() || cursor_dir.is_dir(),
        config_path: cursor_cfg,
        kind: ConfigKind::JsonMcpServers,
    });

    // 5. Windsurf (%USERPROFILE%\.codeium\windsurf\mcp_config.json)
    let windsurf_dir = homes.user_profile.join(".codeium").join("windsurf");
    let windsurf_cfg = windsurf_dir.join("mcp_config.json");
    targets.push(AgentTarget {
        name: "Windsurf",
        detected: windsurf_cfg.is_file() || windsurf_dir.is_dir(),
        config_path: windsurf_cfg,
        kind: ConfigKind::JsonMcpServers,
    });

    // 6. Codex CLI (%USERPROFILE%\.codex\config.toml)
    let codex_dir = homes.user_profile.join(".codex");
    let codex_cfg = codex_dir.join("config.toml");
    targets.push(AgentTarget {
        name: "Codex CLI",
        detected: codex_cfg.is_file() || codex_dir.is_dir(),
        config_path: codex_cfg,
        kind: ConfigKind::CodexToml,
    });

    for instance in detect_t3_antigravity_dirs(homes) {
        targets.push(AgentTarget {
            name: "T3 Code (Antigravity)",
            config_path: instance.join("config").join("mcp_config.json"),
            detected: true,
            kind: ConfigKind::JsonMcpServers,
        });
    }

    targets
}

macro_rules! hybrid_rule_body {
    () => {
        r#"# fastsh Usage (Windows, hybrid)
- Prefer `fastsh` MCP (`run`, `run_batch`, `session`) over PowerShell/Bash for file/code searches, line/symbol counts, JSON/log/text processing, parallel multi-command lookups, web documentation fetching, and background server sessions.
- Batch independent read/check commands in one `run_batch` call (`cwd` + `cmds: [...]`), or use `jobs: [{id, cmd, after: ["prev"]}]` for dependent steps (`$OUT_prev` / `$FILE_prev`).
- Zero-spawn built-ins (64 MB RAM cache): `rg` (`--counts`, `-a`), `fd`, `outline`, `slice file:A-B`, `jq`, `awk`, `sed`, `diff`, `wc`, `sort`, `head`, `tail`, `stat`, `du`, `compact`.
- Read web docs in 2 steps: `fetch <url>` for the `L...` structural map (1h cache), then `--query`, `--section`, `--find`, or `--lines A-B`.
- Manage dev servers/REPLs via `session(action="start", wait_for="READY"|"port:3000")`, then `read`, `write`, `kill`.
- Use the host's native PowerShell/Bash tool normally for shell control flow (`for`/`while`/`if`), heredocs, interactive TTYs, or Windows PowerShell cmdlets.
"#
    };
}

const AGENT_RULE_CONTENT: &str = hybrid_rule_body!();

const AGY_ALWAYS_ON_RULE_CONTENT: &str = concat!(
    r#"---
trigger: always_on
description: "Prefer fastsh MCP for searches, text processing, batched lookups, web docs, and server sessions; use the native shell when shell features are needed."
---

"#,
    hybrid_rule_body!()
);

fn is_claude_code_present(homes: &HomePaths) -> bool {
    homes.user_profile.join(".claude.json").is_file() || homes.user_profile.join(".claude").is_dir()
}

struct RuleTarget {
    path: PathBuf,
    content: &'static str,
    detected: bool,
}

struct HookTarget {
    path: PathBuf,
    detected: bool,
}

fn rule_files(homes: &HomePaths, t3_dirs: &[PathBuf]) -> Vec<RuleTarget> {
    let claude_dir = homes.user_profile.join(".claude");
    let gemini_dir = homes.user_profile.join(".gemini");
    let agy_ide_dir = gemini_dir.join("antigravity");

    let mut files = vec![
        RuleTarget {
            path: claude_dir.join("rules").join("fastsh.md"),
            content: AGENT_RULE_CONTENT,
            detected: is_claude_code_present(homes),
        },
        RuleTarget {
            path: gemini_dir.join("config").join("rules").join("fastsh.md"),
            content: AGY_ALWAYS_ON_RULE_CONTENT,
            detected: gemini_dir.is_dir(),
        },
        RuleTarget {
            path: agy_ide_dir.join("global_workflows").join("fastsh.md"),
            content: AGENT_RULE_CONTENT,
            detected: agy_ide_dir.is_dir(),
        },
    ];
    files.extend(t3_dirs.iter().map(|dir| RuleTarget {
        path: dir.join("config").join("rules").join("fastsh.md"),
        content: AGY_ALWAYS_ON_RULE_CONTENT,
        detected: true,
    }));
    files
}

fn is_backup_file_name(name: &str, base_name: &str) -> bool {
    let Some(rest) = name.strip_prefix(base_name) else {
        return false;
    };
    rest == ".fastsh.bak"
        || rest
            .strip_prefix(".fastsh.bak.")
            .is_some_and(|suffix| {
                !suffix.is_empty()
                    && suffix.bytes().all(|b| b.is_ascii_digit())
                    && suffix.parse::<usize>().is_ok()
            })
}

fn backup_customized_rule(path: &Path, current_bytes: &[u8]) -> Result<bool, String> {
    // 欠番があっても重複バックアップを作らないよう、先に既存の .fastsh.bak* を全件確認する
    if let (Some(parent), Some(base_name)) =
        (path.parent(), path.file_name().and_then(|n| n.to_str()))
    {
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| is_backup_file_name(name, base_name))
                    && fs::read(entry.path()).is_ok_and(|bytes| bytes == current_bytes)
                {
                    return Ok(false);
                }
            }
        }
    }

    let mut index = 0usize;
    loop {
        let mut bak = path.as_os_str().to_os_string();
        if index == 0 {
            bak.push(".fastsh.bak");
        } else {
            bak.push(format!(".fastsh.bak.{index}"));
        }
        let slot = PathBuf::from(bak);
        if slot.exists() || slot.symlink_metadata().is_ok() {
            index += 1;
            continue;
        }
        fs::copy(path, &slot)
            .map_err(|e| format!("backup failed ({}): {e}", slot.display()))?;
        return Ok(true);
    }
}

fn write_rule_file(path: &Path, content: &str) -> Result<bool, String> {
    let backed_up = if path.is_file() {
        let current_bytes =
            fs::read(path).map_err(|e| format!("read error ({}): {e}", path.display()))?;
        if current_bytes != content.as_bytes() {
            backup_customized_rule(path, &current_bytes)?
        } else {
            false
        }
    } else {
        false
    };
    atomic_write_text(path, content)?;
    Ok(backed_up)
}

fn antigravity_hook_files(homes: &HomePaths, t3_dirs: &[PathBuf]) -> Vec<HookTarget> {
    let gemini_dir = homes.user_profile.join(".gemini");
    let mut files = vec![HookTarget {
        path: gemini_dir.join("config").join("hooks.json"),
        detected: gemini_dir.is_dir(),
    }];
    files.extend(t3_dirs.iter().map(|dir| HookTarget {
        path: dir.join("config").join("hooks.json"),
        detected: true,
    }));
    files
}

fn claude_settings_path(homes: &HomePaths) -> PathBuf {
    homes.user_profile.join(".claude").join("settings.json")
}

const RULE_BLOCK_START: &str = "<!-- fastsh:start -->";
const RULE_BLOCK_END: &str = "<!-- fastsh:end -->";

fn codex_agents_md_path(homes: &HomePaths) -> PathBuf {
    homes.user_profile.join(".codex").join("AGENTS.md")
}

struct CodeFence {
    marker: char,
    len: usize,
}

impl CodeFence {
    fn parse(line: &str) -> Option<(Self, &str)> {
        // CommonMark: 先頭インデントは 0..=3 個の半角スペースのみ（4個以上やタブはインデントコードブロック）
        let body = line.trim_start_matches(' ');
        if line.len() - body.len() > 3 {
            return None;
        }
        let marker = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let info = body.trim_start_matches(marker);
        let len = body.len() - info.len();
        (len >= 3).then_some((Self { marker, len }, info))
    }

    fn opening(line: &str) -> Option<Self> {
        let (fence, info) = Self::parse(line)?;
        // CommonMark: バッククォートのフェンスは情報文字列にバッククォートを含められない
        (fence.marker == '~' || !info.contains('`')).then_some(fence)
    }

    fn is_closed_by(&self, line: &str) -> bool {
        Self::parse(line).is_some_and(|(fence, rest)| {
            fence.marker == self.marker && fence.len >= self.len && rest.trim().is_empty()
        })
    }
}

fn is_top_level_marker(content: &str, marker: &str) -> bool {
    content
        .strip_prefix(marker)
        .is_some_and(|rest| rest.trim_matches([' ', '\t', '\r', '\n']).is_empty())
}

fn managed_block_range(text: &str) -> Option<std::ops::Range<usize>> {
    let mut offset = 0;
    let mut nearest_open_offset = None;
    let mut open_fence: Option<CodeFence> = None;
    for line in text.split_inclusive('\n') {
        let content = strip_bom(line);
        if let Some(fence) = &open_fence {
            if fence.is_closed_by(content) {
                open_fence = None;
            }
        } else if let Some(fence) = CodeFence::opening(content) {
            open_fence = Some(fence);
        } else if is_top_level_marker(content, RULE_BLOCK_START) {
            nearest_open_offset = Some(offset);
        } else if is_top_level_marker(content, RULE_BLOCK_END) {
            if let Some(begin) = nearest_open_offset {
                return Some(begin..offset + line.len());
            }
        }
        offset += line.len();
    }
    None
}

fn read_text_or_empty(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("read error: {e}")),
    }
}

fn upsert_managed_block(path: &Path, body: &str) -> Result<bool, String> {
    let existing = read_text_or_empty(path)?;
    let block = format!("{RULE_BLOCK_START}\n{body}\n{RULE_BLOCK_END}\n");
    let has_user_text = !strip_bom(&existing).trim().is_empty();
    let updated = match managed_block_range(&existing) {
        Some(range) => {
            let mut text = existing.clone();
            text.replace_range(range, &block);
            text
        }
        None if has_user_text => {
            let separator = if existing.ends_with('\n') { "\n" } else { "\n\n" };
            format!("{existing}{separator}{block}")
        }
        None => block,
    };
    if updated == existing {
        return Ok(false);
    }
    if managed_block_range(&updated).is_none() {
        return Err("an unclosed code fence would hide the fastsh block; close it and rerun".to_string());
    }
    let backed_up = has_user_text && ensure_backup(path)?;
    atomic_write_text(path, &updated)?;
    Ok(backed_up)
}

fn trim_appended_block_separator<'a>(before: &'a str, after: &str) -> &'a str {
    if !after.is_empty() || !(before.ends_with("\n\n") || before.ends_with("\n\r\n")) {
        return before;
    }
    let before = before.strip_suffix('\n').unwrap_or(before);
    before.strip_suffix('\r').unwrap_or(before)
}

fn remove_managed_block(path: &Path) -> Result<bool, String> {
    let existing = read_text_or_empty(path)?;
    let Some(range) = managed_block_range(&existing) else {
        return Ok(false);
    };
    let after = &existing[range.end..];
    let before = trim_appended_block_separator(&existing[..range.start], after);
    let mut remaining = format!("{before}{after}");
    if strip_bom(&remaining).trim().is_empty() {
        remaining.clear();
    } else {
        ensure_backup(path)?;
    }
    atomic_write_text(path, &remaining)?;
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookHost {
    Antigravity,
    ClaudeCode,
}

impl HookHost {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "claude-code" | "claude" => Ok(Self::ClaudeCode),
            other => Err(format!(
                "unsupported hook host '{other}' (expected antigravity or claude-code)"
            )),
        }
    }
}

fn allow_json(host: HookHost) -> String {
    match host {
        HookHost::Antigravity => r#"{"decision":"ask"}"#.to_string(),
        HookHost::ClaudeCode => "{}".to_string(),
    }
}

fn deny_json(host: HookHost) -> String {
    match host {
        HookHost::Antigravity => serde_json::to_string(&json!({
            "decision": "deny",
            "reason": "Blocked by fastsh hook: use fastsh MCP (run, run_batch, or session) instead of built-in run_command. Include `# allow-shell` only if an interactive TTY or host-only shell env is strictly required."
        }))
        .unwrap_or_else(|_| r#"{"decision":"deny","reason":"Use fastsh MCP instead of run_command."}"#.to_string()),
        HookHost::ClaudeCode => serde_json::to_string(&json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "Blocked by fastsh hook: use fastsh MCP (run, run_batch, or session) instead of built-in Bash. Include `# allow-shell` only if an interactive TTY is strictly required."
            }
        }))
        .unwrap_or_else(|_| "{}".to_string()),
    }
}

fn should_allow_native_shell(cmd: &str, is_daemon: bool) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || is_daemon {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    low.contains("# allow-shell")
        || low.contains("fastsh_allow_shell")
        || low.contains("antigravity_")
        || low.contains("fastsh.exe")
        || low.contains("fastsh-windows")
        || low.contains("fastsh install")
        || low.contains("fastsh uninstall")
}

pub fn evaluate_pre_tool_use_hook(host: HookHost, stdin_json: &str) -> String {
    if std::env::var_os("FASTSH_DISABLE_HOOK").is_some() {
        return allow_json(host);
    }
    let trimmed = stdin_json.trim();
    if trimmed.is_empty() {
        return allow_json(host);
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return allow_json(host);
    };

    let (tool_name, cmd, is_daemon) = match host {
        HookHost::Antigravity => {
            let name = val
                .get("toolCall")
                .and_then(|t| t.get("name"))
                .and_then(|v| v.as_str());
            if let Some(n) = name {
                if n != "run_command" {
                    return allow_json(host);
                }
            }
            let args = val.get("toolCall").and_then(|t| t.get("args"));
            let cmd = args
                .and_then(|a| a.get("CommandLine").or_else(|| a.get("command")))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let daemon = args
                .and_then(|a| a.get("IsDaemon"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            (name, cmd, daemon)
        }
        HookHost::ClaudeCode => {
            let name = val.get("tool_name").and_then(|v| v.as_str());
            if let Some(n) = name {
                if n != "Bash" {
                    return allow_json(host);
                }
            }
            let args = val.get("tool_input");
            let cmd = args
                .and_then(|a| a.get("command"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let daemon = args
                .and_then(|a| a.get("run_in_background"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            (name, cmd, daemon)
        }
    };

    if tool_name.is_none() && cmd.is_empty() {
        return allow_json(host);
    }
    if should_allow_native_shell(cmd, is_daemon) {
        return allow_json(host);
    }
    deny_json(host)
}

pub fn run_hook(host_raw: &str) -> Result<String, String> {
    let host = HookHost::parse(host_raw)?;
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    Ok(evaluate_pre_tool_use_hook(host, &input))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AgentStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub detected: bool,
    pub configured: bool,
}

fn canonical_agent_meta(target_name: &str) -> (&'static str, &'static str) {
    match target_name {
        "Antigravity" | "Antigravity IDE" => ("antigravity", "Antigravity"),
        "Claude Code" => ("claude-code", "Claude Code"),
        "Claude Desktop" => ("claude-desktop", "Claude Desktop"),
        "Cursor" => ("cursor", "Cursor"),
        "Windsurf" => ("windsurf", "Windsurf"),
        "Codex CLI" => ("codex", "Codex CLI"),
        "T3 Code (Antigravity)" => ("t3-antigravity", "T3 Code (Antigravity)"),
        _ => ("other", "Other"),
    }
}

fn is_target_configured(t: &AgentTarget) -> bool {
    if !t.config_path.is_file() {
        return false;
    }
    let Ok(raw) = fs::read_to_string(&t.config_path) else {
        return false;
    };
    match t.kind {
        ConfigKind::JsonMcpServers => serde_json::from_str::<Value>(strip_bom(&raw))
            .ok()
            .and_then(|v| v.get("mcpServers").and_then(|m| m.get("fastsh")).cloned())
            .is_some(),
        ConfigKind::CodexToml => has_codex_fastsh_section(&raw),
    }
}

/// Inspects detected AI hosts and whether `fastsh` is configured in their MCP config (zero PII paths).
pub fn inspect_agent_status() -> Vec<AgentStatus> {
    let Ok(homes) = HomePaths::from_env() else {
        return Vec::new();
    };
    let mut out: Vec<AgentStatus> = Vec::new();
    for t in detect_targets(&homes) {
        let (id, canon_name) = canonical_agent_meta(t.name);
        let configured = is_target_configured(&t);
        if let Some(existing) = out.iter_mut().find(|a| a.id == id) {
            existing.detected |= t.detected;
            existing.configured |= configured;
        } else {
            out.push(AgentStatus {
                id,
                name: canon_name,
                detected: t.detected,
                configured,
            });
        }
    }
    out
}

#[allow(dead_code)]
pub fn run_install(dry_run: bool, root: Option<&str>) -> Result<String, String> {
    run_install_opts(dry_run, root, false, false)
}

pub fn run_install_opts(
    dry_run: bool,
    root: Option<&str>,
    with_rules: bool,
    no_hooks: bool,
) -> Result<String, String> {
    let homes = HomePaths::from_env()?;
    let current_exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let resolved_root = match root {
        Some(r) => Some(
            crate::shell::resolve_root_dir(r)
                .map_err(|e| format!("invalid --root '{r}': {e}"))?
                .to_string_lossy()
                .into_owned(),
        ),
        None => None,
    };
    run_install_with_opts(
        &homes,
        &current_exe,
        dry_run,
        resolved_root.as_deref(),
        with_rules,
        no_hooks,
    )
}

pub fn run_uninstall(dry_run: bool) -> Result<String, String> {
    let homes = HomePaths::from_env()?;
    run_uninstall_with_paths(&homes, dry_run)
}

#[allow(dead_code)]
pub fn run_install_with_paths(
    homes: &HomePaths,
    source_exe: &Path,
    dry_run: bool,
    root: Option<&str>,
) -> Result<String, String> {
    run_install_with_opts(homes, source_exe, dry_run, root, false, false)
}

pub fn run_install_with_opts(
    homes: &HomePaths,
    source_exe: &Path,
    dry_run: bool,
    root: Option<&str>,
    with_rules: bool,
    no_hooks: bool,
) -> Result<String, String> {
    let start = Instant::now();
    let target_exe = homes.local_appdata.join("fastsh").join("fastsh.exe");

    let same_exe = match (
        crate::shell::canonicalize_clean(source_exe),
        crate::shell::canonicalize_clean(&target_exe),
    ) {
        (Ok(a), Ok(b)) => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    };

    let mut out = String::new();
    if dry_run {
        out.push_str("fastsh install (dry-run — no files modified)\n");
    } else {
        out.push_str("fastsh install\n");
    }
    out.push_str("==============\n");

    if same_exe {
        out.push_str(&format!("Binary: {} (already installed here)\n", target_exe.display()));
    } else if dry_run {
        out.push_str(&format!(
            "Binary: would copy {} -> {}\n",
            source_exe.display(),
            target_exe.display()
        ));
    } else {
        install_binary(source_exe, &target_exe)?;
        out.push_str(&format!("Binary: installed -> {}\n", target_exe.display()));
    }

    let shortcut_path = start_menu_shortcut_path(homes);
    if dry_run {
        out.push_str(&format!(
            "Start Menu: would create {}\n\n",
            shortcut_path.display()
        ));
    } else {
        match create_start_menu_shortcut(&shortcut_path, &target_exe) {
            Ok(()) => out.push_str(&format!(
                "Start Menu: created -> {} (searchable in Windows Start)\n\n",
                shortcut_path.display()
            )),
            Err(e) => out.push_str(&format!(
                "Start Menu: warning ({}): {e}\n\n",
                shortcut_path.display()
            )),
        }
    }

    let mut args = vec!["mcp".to_string()];
    if let Some(r) = root {
        args.push("--root".to_string());
        args.push(r.to_string());
    }

    let targets = detect_targets(homes);
    let mut updated_count = 0usize;
    out.push_str("Agents:\n");

    for t in &targets {
        if !t.detected {
            out.push_str(&format!("  - {:<21} not detected ({})\n", t.name, t.config_path.display()));
            continue;
        }
        updated_count += 1;
        if dry_run {
            out.push_str(&format!(
                "  ✔ {:<21} would update {}\n",
                t.name,
                t.config_path.display()
            ));
            continue;
        }

        let res = match t.kind {
            ConfigKind::JsonMcpServers => upsert_json_config(&t.config_path, &target_exe, &args),
            ConfigKind::CodexToml => upsert_codex_toml_config(&t.config_path, &target_exe, &args),
        };
        match res {
            Ok(backed_up) => {
                let bak_note = if backed_up { " (backup saved)" } else { "" };
                out.push_str(&format!(
                    "  ✔ {:<21} updated {}{}\n",
                    t.name,
                    t.config_path.display(),
                    bak_note
                ));
            }
            Err(e) => {
                out.push_str(&format!(
                    "  ✗ {:<21} failed {}: {}\n",
                    t.name,
                    t.config_path.display(),
                    e
                ));
            }
        }
    }

    if updated_count > 0 {
        out.push_str("\nRestart your AI agent (or reload MCP servers) to activate `fastsh`.\n");
    } else {
        out.push_str("\nNo supported AI agent config directories detected.\n");
    }
    if with_rules {
        let claude_detected = is_claude_code_present(homes);
        let t3_dirs = detect_t3_antigravity_dirs(homes);

        out.push_str("\nAgent Rules:\n");
        for rule in rule_files(homes, &t3_dirs) {
            if !rule.detected {
                continue;
            }
            let path = rule.path.display();
            if dry_run {
                out.push_str(&format!("  ✔ would write {path}\n"));
            } else {
                match write_rule_file(&rule.path, rule.content) {
                    Ok(bak) => {
                        let note = if bak { " (backup saved)" } else { "" };
                        out.push_str(&format!("  ✔ wrote {path}{note}\n"));
                    }
                    Err(e) => out.push_str(&format!("  ✗ failed {path}: {e}\n")),
                }
            }
        }
        if homes.user_profile.join(".codex").is_dir() {
            let agents_md = codex_agents_md_path(homes);
            if dry_run {
                out.push_str(&format!("  ✔ would update {}\n", agents_md.display()));
            } else {
                match upsert_managed_block(&agents_md, AGENT_RULE_CONTENT) {
                    Ok(bak) => {
                        let note = if bak { " (backup saved)" } else { "" };
                        out.push_str(&format!("  ✔ updated {}{}\n", agents_md.display(), note));
                    }
                    Err(e) => out.push_str(&format!("  ✗ failed {}: {e}\n", agents_md.display())),
                }
            }
        }

        let agy_hook_targets: Vec<PathBuf> = antigravity_hook_files(homes, &t3_dirs)
            .into_iter()
            .filter_map(|hook| hook.detected.then_some(hook.path))
            .collect();
        if no_hooks {
            remove_installed_hooks(homes, &t3_dirs, dry_run, &mut out);
        } else if !agy_hook_targets.is_empty() || claude_detected {
            out.push_str("\nEnforcement Hooks:\n");
            for agy_hooks in &agy_hook_targets {
                if dry_run {
                    out.push_str(&format!("  ✔ would update {}\n", agy_hooks.display()));
                } else {
                    match upsert_antigravity_hook(agy_hooks, &target_exe) {
                        Ok(bak) => {
                            let note = if bak { " (backup saved)" } else { "" };
                            out.push_str(&format!("  ✔ updated {}{}\n", agy_hooks.display(), note));
                        }
                        Err(e) => out.push_str(&format!("  ✗ failed {}: {e}\n", agy_hooks.display())),
                    }
                }
            }
            let claude_settings = claude_settings_path(homes);
            if claude_detected {
                if dry_run {
                    out.push_str(&format!("  ✔ would update {}\n", claude_settings.display()));
                } else {
                    match upsert_claude_code_hook(&claude_settings, &target_exe) {
                        Ok(bak) => {
                            let note = if bak { " (backup saved)" } else { "" };
                            out.push_str(&format!(
                                "  ✔ updated {}{}\n",
                                claude_settings.display(),
                                note
                            ));
                        }
                        Err(e) => {
                            out.push_str(&format!("  ✗ failed {}: {e}\n", claude_settings.display()))
                        }
                    }
                }
            }
        }
    }
    let ms = start.elapsed().as_millis();
    out.push_str(&format!("[{ms}ms · install]"));
    Ok(out)
}

pub fn run_uninstall_with_paths(homes: &HomePaths, dry_run: bool) -> Result<String, String> {
    let start = Instant::now();
    let mut out = String::new();
    if dry_run {
        out.push_str("fastsh uninstall (dry-run — no files modified)\n");
    } else {
        out.push_str("fastsh uninstall\n");
    }
    out.push_str("================\n\nAgents:\n");

    let targets = detect_targets(homes);
    for t in &targets {
        if !t.config_path.is_file() {
            out.push_str(&format!("  - {:<21} not found ({})\n", t.name, t.config_path.display()));
            continue;
        }
        if dry_run {
            let has_entry = match t.kind {
                ConfigKind::JsonMcpServers => fs::read_to_string(&t.config_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(strip_bom(&s)).ok())
                    .and_then(|v| v.get("mcpServers").and_then(|m| m.get("fastsh")).cloned())
                    .is_some(),
                ConfigKind::CodexToml => fs::read_to_string(&t.config_path)
                    .map(|s| has_codex_fastsh_section(&s))
                    .unwrap_or(false),
            };
            if has_entry {
                out.push_str(&format!(
                    "  ✔ {:<21} would remove fastsh from {}\n",
                    t.name,
                    t.config_path.display()
                ));
            } else {
                out.push_str(&format!(
                    "  - {:<21} fastsh not present ({})\n",
                    t.name,
                    t.config_path.display()
                ));
            }
            continue;
        }

        let res = match t.kind {
            ConfigKind::JsonMcpServers => remove_json_config(&t.config_path),
            ConfigKind::CodexToml => remove_codex_toml_config(&t.config_path),
        };
        match res {
            Ok(true) => out.push_str(&format!(
                "  ✔ {:<21} removed fastsh from {}\n",
                t.name,
                t.config_path.display()
            )),
            Ok(false) => out.push_str(&format!(
                "  - {:<21} fastsh not present ({})\n",
                t.name,
                t.config_path.display()
            )),
            Err(e) => out.push_str(&format!(
                "  ✗ {:<21} failed {}: {}\n",
                t.name,
                t.config_path.display(),
                e
            )),
        }
    }

    let t3_dirs = detect_t3_antigravity_dirs(homes);
    let existing_rules: Vec<PathBuf> = rule_files(homes, &t3_dirs)
        .into_iter()
        .map(|rule| rule.path)
        .filter(|p| p.is_file())
        .collect();
    let agents_md = codex_agents_md_path(homes);
    let has_codex_block =
        fs::read_to_string(&agents_md).is_ok_and(|s| managed_block_range(&s).is_some());
    if !existing_rules.is_empty() || has_codex_block {
        out.push_str("\nAgent Rules:\n");
        for rule in &existing_rules {
            if dry_run {
                out.push_str(&format!("  ✔ would remove {}\n", rule.display()));
            } else {
                match fs::remove_file(rule) {
                    Ok(()) => out.push_str(&format!("  ✔ removed {}\n", rule.display())),
                    Err(e) => out.push_str(&format!("  ✗ failed {}: {e}\n", rule.display())),
                }
            }
        }
        if has_codex_block {
            if dry_run {
                out.push_str(&format!("  ✔ would remove fastsh block from {}\n", agents_md.display()));
            } else {
                match remove_managed_block(&agents_md) {
                    Ok(true) => out.push_str(&format!(
                        "  ✔ removed fastsh block from {}\n",
                        agents_md.display()
                    )),
                    Ok(false) => {}
                    Err(e) => out.push_str(&format!("  ✗ failed {}: {e}\n", agents_md.display())),
                }
            }
        }
    }

    remove_installed_hooks(homes, &t3_dirs, dry_run, &mut out);

    let shortcut_path = start_menu_shortcut_path(homes);
    if shortcut_path.is_file() {
        out.push_str("\nStart Menu:\n");
        if dry_run {
            out.push_str(&format!("  ✔ would remove {}\n", shortcut_path.display()));
        } else {
            match remove_start_menu_shortcut(&shortcut_path) {
                Ok(true) => out.push_str(&format!("  ✔ removed {}\n", shortcut_path.display())),
                Ok(false) => {}
                Err(e) => out.push_str(&format!("  ✗ failed {}: {e}\n", shortcut_path.display())),
            }
        }
    }

    let ms = start.elapsed().as_millis();
    out.push_str(&format!("\n[{ms}ms · uninstall]"));
    Ok(out)
}

fn remove_installed_hooks(homes: &HomePaths, t3_dirs: &[PathBuf], dry_run: bool, out: &mut String) {
    let agy_hook_targets: Vec<PathBuf> = antigravity_hook_files(homes, t3_dirs)
        .into_iter()
        .map(|hook| hook.path)
        .filter(|p| antigravity_hooks_has_fastsh(p))
        .collect();
    let claude_settings = claude_settings_path(homes);
    let has_claude_hook = claude_settings_has_fastsh(&claude_settings);
    if !agy_hook_targets.is_empty() || has_claude_hook {
        out.push_str("\nEnforcement Hooks:\n");
        for agy_hooks in &agy_hook_targets {
            if dry_run {
                out.push_str(&format!("  ✔ would remove fastsh hook from {}\n", agy_hooks.display()));
            } else {
                match remove_antigravity_hook(agy_hooks) {
                    Ok(true) => out.push_str(&format!("  ✔ removed fastsh hook from {}\n", agy_hooks.display())),
                    Ok(false) => {}
                    Err(e) => out.push_str(&format!("  ✗ failed {}: {e}\n", agy_hooks.display())),
                }
            }
        }
        if has_claude_hook {
            if dry_run {
                out.push_str(&format!("  ✔ would remove fastsh hook from {}\n", claude_settings.display()));
            } else {
                match remove_claude_code_hook(&claude_settings) {
                    Ok(true) => out.push_str(&format!(
                        "  ✔ removed fastsh hook from {}\n",
                        claude_settings.display()
                    )),
                    Ok(false) => {}
                    Err(e) => out.push_str(&format!("  ✗ failed {}: {e}\n", claude_settings.display())),
                }
            }
        }
    }
}

fn install_binary(source_exe: &Path, target_exe: &Path) -> Result<(), String> {
    if let Some(parent) = target_exe.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let pid = std::process::id();
    let tmp_exe = target_exe.with_extension(format!("exe.tmp.{pid}"));
    let old_exe = target_exe.with_extension(format!("exe.old.{pid}"));
    let _ = fs::remove_file(&tmp_exe);
    let _ = fs::remove_file(&old_exe);

    fs::copy(source_exe, &tmp_exe)
        .map_err(|e| format!("failed to copy to {}: {e}", tmp_exe.display()))?;

    let moved_old = if target_exe.exists() {
        if let Err(e) = fs::rename(target_exe, &old_exe) {
            let _ = fs::remove_file(&tmp_exe);
            return Err(format!("failed to rotate existing binary {}: {e}", target_exe.display()));
        }
        true
    } else {
        false
    };

    if let Err(e) = fs::rename(&tmp_exe, target_exe) {
        if moved_old {
            let _ = fs::rename(&old_exe, target_exe);
        }
        let _ = fs::remove_file(&tmp_exe);
        return Err(format!("failed to install {}: {e}", target_exe.display()));
    }

    if moved_old {
        let _ = fs::remove_file(&old_exe);
    }
    Ok(())
}

fn start_menu_shortcut_path(homes: &HomePaths) -> PathBuf {
    homes
        .appdata
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("fastsh.lnk")
}

#[cfg(windows)]
fn to_wide_z(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn create_start_menu_shortcut(shortcut_path: &Path, target_exe: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHChangeNotify(
            w_event_id: i32,
            u_flags: u32,
            dw_item1: *const c_void,
            dw_item2: *const c_void,
        );
    }

    const CLSID_SHELL_LINK: Guid = Guid {
        data1: 0x0002_1401,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };
    const IID_ISHELL_LINK_W: Guid = Guid {
        data1: 0x0002_14F9,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };
    const IID_IPERSIST_FILE: Guid = Guid {
        data1: 0x0000_010b,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };

    struct ComInitGuard(bool);
    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct ComPtr(*mut c_void);
    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let vtbl = *(self.0 as *const *const *const c_void);
                    let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                        std::mem::transmute(*vtbl.add(2));
                    release(self.0);
                }
            }
        }
    }

    fn check_hr(step: &str, hr: i32) -> Result<(), String> {
        if hr < 0 {
            Err(format!("{step} failed (HRESULT 0x{:08X})", hr as u32))
        } else {
            Ok(())
        }
    }

    fn path_wide_z(p: &Path) -> Vec<u16> {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    if let Some(parent) = shortcut_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const SW_SHOWMINNOACTIVE: i32 = 7;

    let co_hr = unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED) };
    let need_uninit = if co_hr == 0 || co_hr == 1 {
        true
    } else if co_hr == RPC_E_CHANGED_MODE {
        false
    } else {
        return Err(format!("CoInitializeEx failed (HRESULT 0x{:08X})", co_hr as u32));
    };
    let _com_guard = ComInitGuard(need_uninit);

    let mut raw_link: *mut c_void = null_mut();
    check_hr(
        "CoCreateInstance(ShellLink)",
        unsafe {
            CoCreateInstance(
                &CLSID_SHELL_LINK,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_ISHELL_LINK_W,
                &mut raw_link,
            )
        },
    )?;
    let shell_link = ComPtr(raw_link);
    let sl_vtbl = unsafe { *(shell_link.0 as *const *const *const c_void) };

    let set_str_slot = |slot: usize, label: &str, w: &[u16]| -> Result<(), String> {
        let f: unsafe extern "system" fn(*mut c_void, *const u16) -> i32 =
            unsafe { std::mem::transmute(*sl_vtbl.add(slot)) };
        check_hr(label, unsafe { f(shell_link.0, w.as_ptr()) })
    };

    let target_w = path_wide_z(target_exe);
    set_str_slot(20, "IShellLinkW::SetPath", &target_w)?;

    if let Some(work_dir) = target_exe.parent() {
        let dir_w = path_wide_z(work_dir);
        set_str_slot(9, "IShellLinkW::SetWorkingDirectory", &dir_w)?;
    }

    let empty_w = to_wide_z("");
    set_str_slot(11, "IShellLinkW::SetArguments", &empty_w)?;

    let desc_w = to_wide_z("fastsh — Local AI agent savings dashboard");
    set_str_slot(7, "IShellLinkW::SetDescription", &desc_w)?;

    let set_icon: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32 =
        unsafe { std::mem::transmute(*sl_vtbl.add(17)) };
    check_hr("IShellLinkW::SetIconLocation", unsafe {
        set_icon(shell_link.0, target_w.as_ptr(), 0)
    })?;

    let set_show: unsafe extern "system" fn(*mut c_void, i32) -> i32 =
        unsafe { std::mem::transmute(*sl_vtbl.add(15)) };
    check_hr("IShellLinkW::SetShowCmd", unsafe {
        set_show(shell_link.0, SW_SHOWMINNOACTIVE)
    })?;

    let query_iface: unsafe extern "system" fn(
        *mut c_void,
        *const Guid,
        *mut *mut c_void,
    ) -> i32 = unsafe { std::mem::transmute(*sl_vtbl) };
    let mut raw_pf: *mut c_void = null_mut();
    check_hr("QueryInterface(IPersistFile)", unsafe {
        query_iface(shell_link.0, &IID_IPERSIST_FILE, &mut raw_pf)
    })?;
    let persist_file = ComPtr(raw_pf);
    let pf_vtbl = unsafe { *(persist_file.0 as *const *const *const c_void) };

    let save_fn: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32 =
        unsafe { std::mem::transmute(*pf_vtbl.add(6)) };
    let lnk_w = path_wide_z(shortcut_path);
    check_hr("IPersistFile::Save", unsafe {
        save_fn(persist_file.0, lnk_w.as_ptr(), 1)
    })?;

    if let Some(parent) = shortcut_path.parent() {
        const SHCNE_UPDATEDIR: i32 = 0x0000_1000;
        const SHCNF_PATHW: u32 = 0x0005;
        let parent_w = path_wide_z(parent);
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW,
                parent_w.as_ptr() as *const c_void,
                null(),
            );
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn create_start_menu_shortcut(_shortcut_path: &Path, _target_exe: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn remove_start_menu_shortcut(shortcut_path: &Path) -> Result<bool, String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null;

    #[link(name = "shell32")]
    extern "system" {
        fn SHChangeNotify(
            w_event_id: i32,
            u_flags: u32,
            dw_item1: *const c_void,
            dw_item2: *const c_void,
        );
    }

    if !shortcut_path.is_file() {
        return Ok(false);
    }
    fs::remove_file(shortcut_path)
        .map_err(|e| format!("failed to remove {}: {e}", shortcut_path.display()))?;
    if let Some(parent) = shortcut_path.parent() {
        const SHCNE_UPDATEDIR: i32 = 0x0000_1000;
        const SHCNF_PATHW: u32 = 0x0005;
        let parent_w: Vec<u16> = parent
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW,
                parent_w.as_ptr() as *const c_void,
                null(),
            );
        }
    }
    Ok(true)
}

#[cfg(not(windows))]
fn remove_start_menu_shortcut(_shortcut_path: &Path) -> Result<bool, String> {
    Ok(false)
}

fn ensure_backup(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let mut bak = path.as_os_str().to_os_string();
    bak.push(".fastsh.bak");
    let bak_path = PathBuf::from(bak);
    if bak_path.exists() {
        return Ok(false);
    }
    fs::copy(path, &bak_path)
        .map_err(|e| format!("backup failed ({}): {e}", bak_path.display()))?;
    Ok(true)
}

fn upsert_json_config(path: &Path, command: &Path, args: &[String]) -> Result<bool, String> {
    let mut root_val = if path.is_file() {
        let raw = fs::read_to_string(path).map_err(|e| format!("read error: {e}"))?;
        let trimmed = strip_bom(&raw).trim();
        if trimmed.is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str::<Value>(trimmed).map_err(|e| format!("invalid JSON: {e}"))?
        }
    } else {
        Value::Object(Map::new())
    };

    let root_obj = root_val
        .as_object_mut()
        .ok_or_else(|| "top-level JSON value must be an object".to_string())?;
    let servers_val = root_obj
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let servers_obj = servers_val
        .as_object_mut()
        .ok_or_else(|| "`mcpServers` must be a JSON object".to_string())?;

    let mut entry = servers_obj
        .get("fastsh")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    entry.insert(
        "command".to_string(),
        Value::String(command.to_string_lossy().into_owned()),
    );
    entry.insert(
        "args".to_string(),
        Value::Array(args.iter().cloned().map(Value::String).collect()),
    );
    servers_obj.insert("fastsh".to_string(), Value::Object(entry));

    let backed_up = ensure_backup(path)?;
    let formatted = serde_json::to_string_pretty(&root_val)
        .map_err(|e| format!("JSON serialize error: {e}"))?;
    atomic_write_text(path, &format!("{formatted}\n"))?;
    Ok(backed_up)
}

fn remove_json_config(path: &Path) -> Result<bool, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read error: {e}"))?;
    let trimmed = strip_bom(&raw).trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let mut root_val =
        serde_json::from_str::<Value>(trimmed).map_err(|e| format!("invalid JSON: {e}"))?;
    let Some(root_obj) = root_val.as_object_mut() else {
        return Ok(false);
    };
    let Some(servers_obj) = root_obj.get_mut("mcpServers").and_then(|v| v.as_object_mut()) else {
        return Ok(false);
    };
    if servers_obj.remove("fastsh").is_none() {
        return Ok(false);
    }
    let _ = ensure_backup(path)?;
    let formatted = serde_json::to_string_pretty(&root_val)
        .map_err(|e| format!("JSON serialize error: {e}"))?;
    atomic_write_text(path, &format!("{formatted}\n"))?;
    Ok(true)
}

fn read_json_object_or_empty(path: &Path) -> Result<Value, String> {
    if !path.is_file() {
        return Ok(Value::Object(Map::new()));
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read error: {e}"))?;
    let trimmed = strip_bom(&raw).trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_str::<Value>(trimmed).map_err(|e| format!("invalid JSON: {e}"))
}

fn write_json_pretty(path: &Path, val: &Value) -> Result<bool, String> {
    let backed_up = ensure_backup(path)?;
    let formatted =
        serde_json::to_string_pretty(val).map_err(|e| format!("JSON serialize error: {e}"))?;
    atomic_write_text(path, &format!("{formatted}\n"))?;
    Ok(backed_up)
}

fn antigravity_hook_command(target_exe: &Path) -> String {
    let exe = target_exe.to_string_lossy();
    format!("if exist \"{exe}\" (\"{exe}\" hook antigravity) else (echo {{\"decision\":\"ask\"}})")
}

fn claude_code_hook_command(target_exe: &Path) -> String {
    let fwd = target_exe.to_string_lossy().replace('\\', "/");
    format!("\"{fwd}\" hook claude-code")
}

fn upsert_antigravity_hook(path: &Path, target_exe: &Path) -> Result<bool, String> {
    let mut root_val = read_json_object_or_empty(path)?;
    let root_obj = root_val
        .as_object_mut()
        .ok_or_else(|| "top-level hooks JSON value must be an object".to_string())?;
    let cmd = antigravity_hook_command(target_exe);
    root_obj.insert(
        "fastsh-enforce".to_string(),
        json!({
            "PreToolUse": [
                {
                    "matcher": "run_command",
                    "hooks": [
                        {
                            "type": "command",
                            "command": cmd,
                            "timeout": 5
                        }
                    ]
                }
            ]
        }),
    );
    write_json_pretty(path, &root_val)
}

fn antigravity_hooks_has_fastsh(path: &Path) -> bool {
    let Ok(val) = read_json_object_or_empty(path) else {
        return false;
    };
    val.get("fastsh-enforce").is_some()
}

fn remove_antigravity_hook(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let mut root_val = read_json_object_or_empty(path)?;
    let Some(root_obj) = root_val.as_object_mut() else {
        return Ok(false);
    };
    if root_obj.remove("fastsh-enforce").is_none() {
        return Ok(false);
    }
    let _ = write_json_pretty(path, &root_val)?;
    Ok(true)
}

fn is_claude_fastsh_hook_item(h: &Value) -> bool {
    h.get("command")
        .and_then(|c| c.as_str())
        .is_some_and(|s| s.contains("fastsh") && s.contains("hook claude-code"))
}

fn is_claude_fastsh_hook_entry(entry: &Value) -> bool {
    entry
        .get("hooks")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.iter().any(is_claude_fastsh_hook_item))
}

fn claude_settings_has_fastsh(path: &Path) -> bool {
    let Ok(val) = read_json_object_or_empty(path) else {
        return false;
    };
    val.get("hooks")
        .and_then(|h| h.get("PreToolUse"))
        .and_then(|p| p.as_array())
        .is_some_and(|arr| arr.iter().any(is_claude_fastsh_hook_entry))
}

fn upsert_claude_code_hook(path: &Path, target_exe: &Path) -> Result<bool, String> {
    let mut root_val = read_json_object_or_empty(path)?;
    let root_obj = root_val
        .as_object_mut()
        .ok_or_else(|| "top-level settings JSON value must be an object".to_string())?;
    let hooks_obj = root_obj
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| "`hooks` must be a JSON object".to_string())?;
    let pre_arr = hooks_obj
        .entry("PreToolUse")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| "`hooks.PreToolUse` must be a JSON array".to_string())?;

    let hook_item = json!({
        "type": "command",
        "command": claude_code_hook_command(target_exe),
        "timeout": 5
    });
    if let Some(existing) = pre_arr.iter_mut().find(|e| is_claude_fastsh_hook_entry(e)) {
        if let Some(hooks) = existing.get_mut("hooks").and_then(|v| v.as_array_mut()) {
            let mut updated_first = false;
            hooks.retain_mut(|item| {
                if is_claude_fastsh_hook_item(item) {
                    if !updated_first {
                        *item = hook_item.clone();
                        updated_first = true;
                        true
                    } else {
                        false
                    }
                } else {
                    true
                }
            });
        }
    } else {
        pre_arr.push(json!({
            "matcher": "Bash",
            "hooks": [hook_item]
        }));
    }
    write_json_pretty(path, &root_val)
}

fn remove_claude_code_hook(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let mut root_val = read_json_object_or_empty(path)?;
    let Some(root_obj) = root_val.as_object_mut() else {
        return Ok(false);
    };
    let Some(hooks_obj) = root_obj.get_mut("hooks").and_then(|v| v.as_object_mut()) else {
        return Ok(false);
    };
    let Some(pre_arr) = hooks_obj.get_mut("PreToolUse").and_then(|v| v.as_array_mut()) else {
        return Ok(false);
    };
    let mut changed = false;
    pre_arr.retain_mut(|entry| {
        let Some(hooks) = entry.get_mut("hooks").and_then(|v| v.as_array_mut()) else {
            return true;
        };
        let before_hooks = hooks.len();
        hooks.retain(|h| !is_claude_fastsh_hook_item(h));
        if hooks.len() == before_hooks {
            true
        } else {
            changed = true;
            !hooks.is_empty()
        }
    });
    if !changed {
        return Ok(false);
    }
    let _ = write_json_pretty(path, &root_val)?;
    Ok(true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodexSection {
    Root,
    Other,
    McpServers,
    FastshMain,
    FastshSubtable,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum MultilineDelim {
    #[default]
    None,
    BasicTriple,
    LiteralTriple,
}

#[derive(Default)]
struct TomlScanState {
    multiline: MultilineDelim,
    bracket_depth: i32,
}

fn update_toml_scan_state(line: &str, state: &mut TomlScanState) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut esc = false;

    while i < bytes.len() {
        match state.multiline {
            MultilineDelim::BasicTriple => {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i..].starts_with(b"\"\"\"") {
                    state.multiline = MultilineDelim::None;
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            MultilineDelim::LiteralTriple => {
                if bytes[i..].starts_with(b"'''") {
                    state.multiline = MultilineDelim::None;
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            MultilineDelim::None => {}
        }

        if in_double {
            if esc {
                esc = false;
            } else if bytes[i] == b'\\' {
                esc = true;
            } else if bytes[i] == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_single {
            if bytes[i] == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }

        if bytes[i] == b'#' {
            break;
        } else if bytes[i..].starts_with(b"\"\"\"") {
            state.multiline = MultilineDelim::BasicTriple;
            i += 3;
        } else if bytes[i..].starts_with(b"'''") {
            state.multiline = MultilineDelim::LiteralTriple;
            i += 3;
        } else if bytes[i] == b'"' {
            in_double = true;
            i += 1;
        } else if bytes[i] == b'\'' {
            in_single = true;
            i += 1;
        } else {
            match bytes[i] {
                b'[' | b'{' => state.bracket_depth += 1,
                b']' | b'}' => state.bracket_depth = (state.bracket_depth - 1).max(0),
                _ => {}
            }
            i += 1;
        }
    }
}

fn parse_toml_header_segments(header: &str) -> Vec<String> {
    let mut segs = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut esc = false;
    for ch in header.chars() {
        if let Some(q) = quote {
            if q == '"' && esc {
                cur.push(ch);
                esc = false;
            } else if q == '"' && ch == '\\' {
                esc = true;
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == '.' {
            segs.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let last = cur.trim().to_string();
    if !last.is_empty() {
        segs.push(last);
    }
    segs
}

fn parse_toml_section_header(line: &str) -> Option<CodexSection> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') {
        return None;
    }
    let (is_array, rest) = if let Some(r) = trimmed.strip_prefix("[[") {
        (true, r)
    } else {
        (false, &trimmed[1..])
    };
    let mut quote: Option<char> = None;
    let mut esc = false;
    let mut close_idx = None;
    let bytes = rest.as_bytes();
    for (idx, ch) in rest.char_indices() {
        if let Some(q) = quote {
            if q == '"' && esc {
                esc = false;
            } else if q == '"' && ch == '\\' {
                esc = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == ']' {
            if is_array {
                if bytes.get(idx + 1) == Some(&b']') {
                    close_idx = Some(idx);
                    break;
                }
            } else {
                close_idx = Some(idx);
                break;
            }
        }
    }
    let end = close_idx?;
    let segs = parse_toml_header_segments(&rest[..end]);
    if segs.len() == 1 && segs[0] == "mcp_servers" && !is_array {
        Some(CodexSection::McpServers)
    } else if segs.len() == 2 && segs[0] == "mcp_servers" && segs[1] == "fastsh" && !is_array {
        Some(CodexSection::FastshMain)
    } else if segs.len() > 2 && segs[0] == "mcp_servers" && segs[1] == "fastsh" {
        Some(CodexSection::FastshSubtable)
    } else {
        Some(CodexSection::Other)
    }
}

fn toml_key_segments(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let mut quote: Option<char> = None;
    let mut esc = false;
    let mut eq_idx = None;
    for (idx, ch) in trimmed.char_indices() {
        if let Some(q) = quote {
            if q == '"' && esc {
                esc = false;
            } else if q == '"' && ch == '\\' {
                esc = true;
            } else if ch == q {
                quote = None;
            }
        } else if ch == '=' {
            eq_idx = Some(idx);
            break;
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == '#' {
            return None;
        }
    }
    let lhs = trimmed[..eq_idx?].trim();
    if lhs.is_empty() {
        return None;
    }
    let segs = parse_toml_header_segments(lhs);
    (!segs.is_empty()).then_some(segs)
}

fn is_codex_fastsh_key(section: CodexSection, segs: &[String]) -> bool {
    match section {
        CodexSection::McpServers => segs.first().map(String::as_str) == Some("fastsh"),
        CodexSection::Root => segs.len() >= 2 && segs[0] == "mcp_servers" && segs[1] == "fastsh",
        _ => false,
    }
}

fn has_codex_fastsh_section(toml: &str) -> bool {
    let clean = strip_bom(toml);
    let mut scan = TomlScanState::default();
    let mut section = CodexSection::Root;
    for line in clean.lines() {
        if scan.multiline == MultilineDelim::None && scan.bracket_depth == 0 {
            if let Some(sec) = parse_toml_section_header(line) {
                section = sec;
                if matches!(sec, CodexSection::FastshMain | CodexSection::FastshSubtable) {
                    return true;
                }
            } else if toml_key_segments(line).is_some_and(|segs| is_codex_fastsh_key(section, &segs)) {
                return true;
            }
        }
        update_toml_scan_state(line, &mut scan);
    }
    false
}

fn strip_codex_fastsh_section(toml: &str) -> (String, bool) {
    let clean = strip_bom(toml);
    let mut kept = Vec::new();
    let mut section = CodexSection::Root;
    let mut scan = TomlScanState::default();
    let mut skipping_stmt = false;
    let mut removed = false;

    for line in clean.lines() {
        if skipping_stmt {
            update_toml_scan_state(line, &mut scan);
            if scan.multiline == MultilineDelim::None && scan.bracket_depth == 0 {
                skipping_stmt = false;
            }
            continue;
        }
        if scan.multiline == MultilineDelim::None && scan.bracket_depth == 0 {
            if let Some(sec) = parse_toml_section_header(line) {
                section = sec;
                if matches!(sec, CodexSection::FastshMain | CodexSection::FastshSubtable) {
                    removed = true;
                    continue;
                }
            } else if toml_key_segments(line).is_some_and(|segs| is_codex_fastsh_key(section, &segs)) {
                removed = true;
                update_toml_scan_state(line, &mut scan);
                if scan.multiline != MultilineDelim::None || scan.bracket_depth > 0 {
                    skipping_stmt = true;
                }
                continue;
            }
        }
        if !matches!(section, CodexSection::FastshMain | CodexSection::FastshSubtable) {
            kept.push(line);
        }
        update_toml_scan_state(line, &mut scan);
    }

    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    let mut res = kept.join("\n");
    if !res.is_empty() {
        res.push('\n');
    }
    (res, removed)
}

fn toml_string(s: &str) -> String {
    if !s.contains('\'') && !s.chars().any(|c| c < ' ') {
        format!("'{s}'")
    } else {
        let mut out = String::with_capacity(s.len() + 4);
        out.push('"');
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }
}

fn upsert_codex_toml_config(path: &Path, command: &Path, args: &[String]) -> Result<bool, String> {
    let backed_up = ensure_backup(path)?;
    let existing = if path.is_file() {
        fs::read_to_string(path).map_err(|e| format!("read error: {e}"))?
    } else {
        String::new()
    };
    let clean = strip_bom(&existing);

    let cmd_str = toml_string(&command.to_string_lossy());
    let args_str = args
        .iter()
        .map(|a| toml_string(a))
        .collect::<Vec<_>>()
        .join(", ");
    let cmd_line = format!("command = {cmd_str}");
    let args_line = format!("args = [{args_str}]");

    let mut out_lines: Vec<String> = Vec::new();
    let mut section = CodexSection::Root;
    let mut scan = TomlScanState::default();
    let mut skipping_stmt = false;
    let mut found_main = false;
    let mut emitted_main_keys = false;

    for line in clean.lines() {
        if skipping_stmt {
            update_toml_scan_state(line, &mut scan);
            if scan.multiline == MultilineDelim::None && scan.bracket_depth == 0 {
                skipping_stmt = false;
            }
            continue;
        }
        if scan.multiline == MultilineDelim::None && scan.bracket_depth == 0 {
            if let Some(sec) = parse_toml_section_header(line) {
                section = sec;
                out_lines.push(line.to_string());
                if sec == CodexSection::FastshMain {
                    found_main = true;
                    emitted_main_keys = true;
                    out_lines.push(cmd_line.clone());
                    out_lines.push(args_line.clone());
                }
                update_toml_scan_state(line, &mut scan);
                continue;
            }
            if let Some(segs) = toml_key_segments(line) {
                if is_codex_fastsh_key(section, &segs) {
                    update_toml_scan_state(line, &mut scan);
                    if scan.multiline != MultilineDelim::None || scan.bracket_depth > 0 {
                        skipping_stmt = true;
                    }
                    continue;
                }
                if section == CodexSection::FastshMain
                    && segs.len() == 1
                    && matches!(segs[0].as_str(), "command" | "args")
                {
                    update_toml_scan_state(line, &mut scan);
                    if scan.multiline != MultilineDelim::None || scan.bracket_depth > 0 {
                        skipping_stmt = true;
                    }
                    continue;
                }
            }
        }
        out_lines.push(line.to_string());
        update_toml_scan_state(line, &mut scan);
    }

    if !found_main || !emitted_main_keys {
        while out_lines.last().is_some_and(|l| l.trim().is_empty()) {
            out_lines.pop();
        }
        if !out_lines.is_empty() {
            out_lines.push(String::new());
        }
        out_lines.push("[mcp_servers.fastsh]".to_string());
        out_lines.push(cmd_line);
        out_lines.push(args_line);
    }

    let mut final_txt = out_lines.join("\n");
    if !final_txt.is_empty() {
        final_txt.push('\n');
    }

    atomic_write_text(path, &final_txt)?;
    Ok(backed_up)
}

fn remove_codex_toml_config(path: &Path) -> Result<bool, String> {
    let existing = fs::read_to_string(path).map_err(|e| format!("read error: {e}"))?;
    let (cleaned, removed) = strip_codex_fastsh_section(&existing);
    if !removed {
        return Ok(false);
    }
    let _ = ensure_backup(path)?;
    atomic_write_text(path, &cleaned)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_homes(tag: &str) -> (PathBuf, HomePaths) {
        let base = std::env::temp_dir().join(format!(
            "fastsh_install_test_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let up = base.join("profile");
        let app = base.join("roaming");
        let loc = base.join("local");
        fs::create_dir_all(&up).unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(&loc).unwrap();
        (
            base,
            HomePaths {
                user_profile: up,
                appdata: app,
                local_appdata: loc,
            },
        )
    }

    #[test]
    fn install_dry_run_makes_zero_modifications() {
        let (base, homes) = temp_homes("dry");
        let agy_dir = homes.user_profile.join(".gemini").join("antigravity");
        fs::create_dir_all(&agy_dir).unwrap();
        let agy_cfg = agy_dir.join("mcp_config.json");
        let orig = r#"{"mcpServers":{"Roblox_Studio":{"command":"cmd.exe"}}}"#;
        fs::write(&agy_cfg, orig).unwrap();

        let src_exe = std::env::current_exe().unwrap();
        let out = run_install_with_paths(&homes, &src_exe, true, None).unwrap();
        assert!(out.contains("dry-run"));
        assert!(out.contains("Antigravity"));
        assert!(!homes.local_appdata.join("fastsh").join("fastsh.exe").exists());
        assert_eq!(fs::read_to_string(&agy_cfg).unwrap(), orig);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn install_and_uninstall_roundtrip_preserves_other_servers_and_comments() {
        let (base, homes) = temp_homes("roundtrip");

        // Setup Antigravity (.gemini/config/mcp_config.json), Claude Code, Cursor, Codex
        let agy_dir = homes.user_profile.join(".gemini").join("config");
        fs::create_dir_all(&agy_dir).unwrap();
        let agy_cfg = agy_dir.join("mcp_config.json");
        fs::write(
            &agy_cfg,
            r#"{"mcpServers":{"Roblox_Studio":{"command":"cmd.exe","args":["/c","mcp.bat"]}}}"#,
        )
        .unwrap();

        let claude_cfg = homes.user_profile.join(".claude.json");
        fs::write(&claude_cfg, r#"{"numStartups":5}"#).unwrap();

        let cursor_dir = homes.user_profile.join(".cursor");
        fs::create_dir_all(&cursor_dir).unwrap();

        let codex_dir = homes.user_profile.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let codex_cfg = codex_dir.join("config.toml");
        fs::write(
            &codex_cfg,
            "# User comment\nmodel = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = 'other.exe'\n",
        )
        .unwrap();

        let fake_root = base.join("allowed_root");
        fs::create_dir_all(&fake_root).unwrap();
        let root_str = fake_root.to_string_lossy().into_owned();
        let src_exe = std::env::current_exe().unwrap();

        let out = run_install_with_paths(&homes, &src_exe, false, Some(&root_str)).unwrap();
        assert!(out.contains("Antigravity"));
        assert!(out.contains("Claude Code"));
        assert!(out.contains("Cursor"));
        assert!(out.contains("Codex CLI"));
        assert!(homes.local_appdata.join("fastsh").join("fastsh.exe").is_file());

        // Check backup created and Roblox_Studio preserved
        assert!(agy_dir.join("mcp_config.json.fastsh.bak").is_file());
        let agy_json: Value = serde_json::from_str(&fs::read_to_string(&agy_cfg).unwrap()).unwrap();
        assert!(agy_json["mcpServers"]["Roblox_Studio"].is_object());
        assert_eq!(agy_json["mcpServers"]["fastsh"]["args"][0], "mcp");
        assert_eq!(agy_json["mcpServers"]["fastsh"]["args"][1], "--root");
        assert_eq!(agy_json["mcpServers"]["fastsh"]["args"][2], root_str);

        // Check Claude Code kept numStartups
        let claude_json: Value = serde_json::from_str(&fs::read_to_string(&claude_cfg).unwrap()).unwrap();
        assert_eq!(claude_json["numStartups"], 5);
        assert!(claude_json["mcpServers"]["fastsh"].is_object());

        // Check Codex preserved comment + other server
        let codex_txt = fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_txt.contains("# User comment"));
        assert!(codex_txt.contains("[mcp_servers.other]"));
        assert!(codex_txt.contains("[mcp_servers.fastsh]"));

        // Uninstall removes ONLY fastsh
        let uout = run_uninstall_with_paths(&homes, false).unwrap();
        assert!(uout.contains("removed fastsh"));

        let agy_after: Value = serde_json::from_str(&fs::read_to_string(&agy_cfg).unwrap()).unwrap();
        assert!(agy_after["mcpServers"]["Roblox_Studio"].is_object());
        assert!(agy_after["mcpServers"].get("fastsh").is_none());

        let codex_after = fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_after.contains("# User comment"));
        assert!(codex_after.contains("[mcp_servers.other]"));
        assert!(!codex_after.contains("[mcp_servers.fastsh]"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn handles_utf8_bom_subkeys_codex_multiline_and_rule_cleanup() {
        let (base, homes) = temp_homes("bom_subkeys");

        let claude_cfg = homes.user_profile.join(".claude.json");
        fs::write(
            &claude_cfg,
            "\u{FEFF}{\"mcpServers\":{\"fastsh\":{\"command\":\"old.exe\",\"args\":[\"mcp\"],\"env\":{\"CUSTOM\":\"1\"}}}}",
        )
        .unwrap();

        let codex_dir = homes.user_profile.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let codex_cfg = codex_dir.join("config.toml");
        fs::write(
            &codex_cfg,
            "\u{FEFF}desc = \"\"\"\n[mcp_servers.fastsh]\n\"\"\"\n\n[mcp_servers.fastsh]\ncommand = 'old'\nargs = [\n  'mcp',\n]\ntool_timeout_sec = 90\n\n[mcp_servers.fastsh.env]\nFOO = 'bar'\n",
        )
        .unwrap();

        let agy_dir = homes.user_profile.join(".gemini").join("config");
        let agy_ide_dir = homes.user_profile.join(".gemini").join("antigravity");
        fs::create_dir_all(&agy_dir).unwrap();
        fs::create_dir_all(&agy_ide_dir).unwrap();
        fs::write(agy_dir.join("mcp_config.json"), "{}").unwrap();

        let src_exe = std::env::current_exe().unwrap();
        let out = run_install_with_opts(&homes, &src_exe, false, None, true, false).unwrap();
        assert!(out.contains("fastsh.md"));

        // Subkey `env` in JSON fastsh entry must be preserved
        let cj: Value = serde_json::from_str(strip_bom(&fs::read_to_string(&claude_cfg).unwrap())).unwrap();
        assert_eq!(cj["mcpServers"]["fastsh"]["env"]["CUSTOM"], "1");

        // Codex multiline desc kept, tool_timeout_sec kept, and [mcp_servers.fastsh.env] kept
        let codex_txt = fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_txt.contains("tool_timeout_sec = 90"));
        assert!(codex_txt.contains("[mcp_servers.fastsh.env]"));
        assert!(codex_txt.contains("FOO = 'bar'"));
        assert!(codex_txt.contains("desc = \"\"\""));

        let claude_rule = homes.user_profile.join(".claude").join("rules").join("fastsh.md");
        let agy_config_rule = agy_dir.join("rules").join("fastsh.md");
        let agy_rule = agy_ide_dir.join("global_workflows").join("fastsh.md");
        assert!(claude_rule.is_file());
        assert!(agy_config_rule.is_file());
        assert!(agy_rule.is_file());

        let uout = run_uninstall_with_paths(&homes, false).unwrap();
        assert!(uout.contains("removed"));
        assert!(!claude_rule.exists());
        assert!(!agy_config_rule.exists());
        assert!(!agy_rule.exists());
        let codex_after = fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_after.contains("desc = \"\"\""));
        assert!(!codex_after.contains("[mcp_servers.fastsh.env]"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn pre_tool_use_hook_blocks_normal_cmds_and_allows_escape_hatches() {
        let agy_deny = evaluate_pre_tool_use_hook(
            HookHost::Antigravity,
            r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"git status"}}}"#,
        );
        let agy_deny_v: Value = serde_json::from_str(&agy_deny).unwrap();
        assert_eq!(agy_deny_v["decision"], "deny");

        let agy_allow_shell = evaluate_pre_tool_use_hook(
            HookHost::Antigravity,
            r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"git push # allow-shell"}}}"#,
        );
        assert_eq!(agy_allow_shell, r#"{"decision":"ask"}"#);

        let agy_daemon = evaluate_pre_tool_use_hook(
            HookHost::Antigravity,
            r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"npm run dev","IsDaemon":true}}}"#,
        );
        assert_eq!(agy_daemon, r#"{"decision":"ask"}"#);

        let agy_env = evaluate_pre_tool_use_hook(
            HookHost::Antigravity,
            r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"echo $ANTIGRAVITY_FOO"}}}"#,
        );
        assert_eq!(agy_env, r#"{"decision":"ask"}"#);

        let agy_self = evaluate_pre_tool_use_hook(
            HookHost::Antigravity,
            r#"{"toolCall":{"name":"run_command","args":{"CommandLine":".\\fastsh.exe install --with-rules"}}}"#,
        );
        assert_eq!(agy_self, r#"{"decision":"ask"}"#);

        let agy_other = evaluate_pre_tool_use_hook(
            HookHost::Antigravity,
            r#"{"toolCall":{"name":"view_file","args":{"AbsolutePath":"C:\\foo"}}}"#,
        );
        assert_eq!(agy_other, r#"{"decision":"ask"}"#);

        assert_eq!(
            evaluate_pre_tool_use_hook(HookHost::Antigravity, "not valid json"),
            r#"{"decision":"ask"}"#
        );

        let cc_deny = evaluate_pre_tool_use_hook(
            HookHost::ClaudeCode,
            r#"{"tool_name":"Bash","tool_input":{"command":"ls -la"}}"#,
        );
        let cc_deny_v: Value = serde_json::from_str(&cc_deny).unwrap();
        assert_eq!(cc_deny_v["hookSpecificOutput"]["permissionDecision"], "deny");

        let cc_allow = evaluate_pre_tool_use_hook(
            HookHost::ClaudeCode,
            r#"{"tool_name":"Bash","tool_input":{"command":"fastsh install --with-rules"}}"#,
        );
        assert_eq!(cc_allow, "{}");
        assert_eq!(evaluate_pre_tool_use_hook(HookHost::ClaudeCode, ""), "{}");
    }

    #[test]
    fn install_with_rules_writes_always_on_rules_and_hooks_and_uninstall_cleans_only_fastsh() {
        let (base, homes) = temp_homes("hooks_roundtrip");
        let agy_cfg_dir = homes.user_profile.join(".gemini").join("config");
        let claude_dir = homes.user_profile.join(".claude");
        fs::create_dir_all(&agy_cfg_dir).unwrap();
        fs::create_dir_all(&claude_dir).unwrap();
        fs::write(agy_cfg_dir.join("mcp_config.json"), "{}").unwrap();
        fs::write(homes.user_profile.join(".claude.json"), "{}").unwrap();

        let agy_hooks_path = agy_cfg_dir.join("hooks.json");
        fs::write(
            &agy_hooks_path,
            r#"{"user-lint":{"PostToolUse":[{"matcher":"run_command","hooks":[{"type":"command","command":"echo ok"}]}]}}"#,
        )
        .unwrap();

        let cc_settings_path = claude_dir.join("settings.json");
        fs::write(
            &cc_settings_path,
            r#"{"model":"sonnet","hooks":{"PreToolUse":[{"matcher":"Edit","hooks":[{"type":"command","command":"user-check.sh"}]}]}}"#,
        )
        .unwrap();

        let src_exe = std::env::current_exe().unwrap();

        // --no-hooks skips hook files cleanly
        let no_hooks_out =
            run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert!(!no_hooks_out.contains("Enforcement Hooks:"));
        let agy_hooks_before: Value =
            serde_json::from_str(&fs::read_to_string(&agy_hooks_path).unwrap()).unwrap();
        assert!(agy_hooks_before.get("fastsh-enforce").is_none());

        // Full --with-rules writes always_on rules and hooks while preserving existing hooks
        let out = run_install_with_opts(&homes, &src_exe, false, None, true, false).unwrap();
        assert!(out.contains("Enforcement Hooks:"));

        let agy_rule = fs::read_to_string(agy_cfg_dir.join("rules").join("fastsh.md")).unwrap();
        assert!(agy_rule.contains("trigger: always_on"));

        let agy_hooks: Value =
            serde_json::from_str(&fs::read_to_string(&agy_hooks_path).unwrap()).unwrap();
        assert!(agy_hooks.get("user-lint").is_some());
        assert_eq!(
            agy_hooks["fastsh-enforce"]["PreToolUse"][0]["matcher"],
            "run_command"
        );
        let agy_cmd = agy_hooks["fastsh-enforce"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(agy_cmd.contains("hook antigravity"));

        let cc_settings: Value =
            serde_json::from_str(&fs::read_to_string(&cc_settings_path).unwrap()).unwrap();
        assert_eq!(cc_settings["model"], "sonnet");
        let pre_arr = cc_settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_arr.len(), 2);

        // Uninstall strips ONLY fastsh rules & hooks
        let uout = run_uninstall_with_paths(&homes, false).unwrap();
        assert!(uout.contains("Enforcement Hooks:"));

        let agy_after: Value =
            serde_json::from_str(&fs::read_to_string(&agy_hooks_path).unwrap()).unwrap();
        assert!(agy_after.get("user-lint").is_some());
        assert!(agy_after.get("fastsh-enforce").is_none());

        let cc_after: Value =
            serde_json::from_str(&fs::read_to_string(&cc_settings_path).unwrap()).unwrap();
        assert_eq!(cc_after["model"], "sonnet");
        let cc_pre_after = cc_after["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(cc_pre_after.len(), 1);
        assert_eq!(cc_pre_after[0]["matcher"], "Edit");

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn install_and_uninstall_manages_start_menu_shortcut() {
        let (base, homes) = temp_homes("shortcut");
        let src_exe = std::env::current_exe().unwrap();
        let lnk = start_menu_shortcut_path(&homes);

        let dry = run_install_with_paths(&homes, &src_exe, true, None).unwrap();
        assert!(dry.contains("Start Menu: would create"));
        assert!(!lnk.exists());

        let inst = run_install_with_paths(&homes, &src_exe, false, None).unwrap();
        assert!(inst.contains("Start Menu: created ->"));
        assert!(lnk.is_file());
        let bytes = fs::read(&lnk).unwrap();
        assert!(bytes.len() > 100);
        assert_eq!(&bytes[0..4], &[0x4C, 0x00, 0x00, 0x00]);

        let un_dry = run_uninstall_with_paths(&homes, true).unwrap();
        assert!(un_dry.contains("Start Menu:"));
        assert!(un_dry.contains("would remove"));
        assert!(lnk.is_file());

        let un = run_uninstall_with_paths(&homes, false).unwrap();
        assert!(un.contains("Start Menu:"));
        assert!(un.contains("removed"));
        assert!(!lnk.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn codex_dotted_keys_claude_shared_matcher_and_no_phantom_agy_config() {
        let (base, homes) = temp_homes("dotted_and_hooks");
        let codex_dir = homes.user_profile.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let codex_cfg = codex_dir.join("config.toml");
        fs::write(
            &codex_cfg,
            "mcp_servers.fastsh.command = 'root-old.exe'\n\n[mcp_servers]\nfastsh.command = 'table-old.exe'\nfastsh.args = ['mcp']\nother = { command = 'keep' }\n",
        )
        .unwrap();

        let claude_dir = homes.user_profile.join(".claude");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::write(homes.user_profile.join(".claude.json"), "{}").unwrap();
        let cc_settings = claude_dir.join("settings.json");
        fs::write(
            &cc_settings,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"my-custom-guard.sh"},{"type":"command","command":"\"C:/old/fastsh.exe\" hook claude-code"}]}]}}"#,
        )
        .unwrap();

        // Antigravity IDE-only machine (no ~/.gemini/config/mcp_config.json)
        let agy_ide_dir = homes.user_profile.join(".gemini").join("antigravity");
        fs::create_dir_all(&agy_ide_dir).unwrap();
        fs::write(agy_ide_dir.join("mcp_config.json"), "{}").unwrap();

        let src_exe = std::env::current_exe().unwrap();
        run_install_with_opts(&homes, &src_exe, false, None, true, false).unwrap();
        // Second install after --with-rules created ~/.gemini/config/{rules,hooks.json}
        run_install_with_opts(&homes, &src_exe, false, None, true, false).unwrap();

        assert!(
            !homes.user_profile.join(".gemini").join("config").join("mcp_config.json").exists(),
            "IDE-only install must not create phantom ~/.gemini/config/mcp_config.json"
        );

        let codex_after_inst = fs::read_to_string(&codex_cfg).unwrap();
        assert!(!codex_after_inst.contains("root-old.exe"));
        assert!(!codex_after_inst.contains("table-old.exe"));
        assert!(codex_after_inst.contains("other = { command = 'keep' }"));
        assert_eq!(codex_after_inst.matches("[mcp_servers.fastsh]").count(), 1);

        let cc_val: Value = serde_json::from_str(&fs::read_to_string(&cc_settings).unwrap()).unwrap();
        let hooks_arr = cc_val["hooks"]["PreToolUse"][0]["hooks"].as_array().unwrap();
        assert_eq!(hooks_arr.len(), 2, "custom sibling hook must stay preserved");
        assert!(hooks_arr.iter().any(|h| h["command"] == "my-custom-guard.sh"));
        assert!(hooks_arr.iter().any(|h| h["command"].as_str().unwrap_or("").contains("hook claude-code")));

        run_uninstall_with_paths(&homes, false).unwrap();
        let codex_after_un = fs::read_to_string(&codex_cfg).unwrap();
        assert!(!codex_after_un.contains("fastsh"));
        assert!(codex_after_un.contains("other = { command = 'keep' }"));

        let cc_after_un: Value = serde_json::from_str(&fs::read_to_string(&cc_settings).unwrap()).unwrap();
        let pre_after_un = cc_after_un["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_after_un.len(), 1);
        assert_eq!(pre_after_un[0]["hooks"].as_array().unwrap().len(), 1);
        assert_eq!(pre_after_un[0]["hooks"][0]["command"], "my-custom-guard.sh");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn t3_code_antigravity_and_codex_agents_md_roundtrip() {
        let (base, homes) = temp_homes("t3_codex");
        let instance = homes
            .user_profile
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join("ac0a3dfd");
        let t3_config = instance.join("config");
        fs::create_dir_all(&t3_config).unwrap();
        let t3_mcp = t3_config.join("mcp_config.json");
        fs::write(&t3_mcp, r#"{"mcpServers":{"hindsight":{"command":"hindsight.exe"}}}"#).unwrap();
        fs::create_dir_all(homes.user_profile.join(".claude")).unwrap();
        let codex_dir = homes.user_profile.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let agents_md = codex_dir.join("AGENTS.md");
        fs::write(&agents_md, "# 自分のルール\n- above\n").unwrap();

        let src_exe = std::env::current_exe().unwrap();
        let out = run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert!(out.contains("T3 Code (Antigravity)"));

        let mcp: Value = serde_json::from_str(&fs::read_to_string(&t3_mcp).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["hindsight"]["command"], "hindsight.exe");
        assert_eq!(mcp["mcpServers"]["fastsh"]["args"][0], "mcp");
        let t3_rule = t3_config.join("rules").join("fastsh.md");
        assert!(fs::read_to_string(&t3_rule)
            .unwrap()
            .starts_with("---\ntrigger: always_on\n"));
        let claude_rule = homes.user_profile.join(".claude").join("rules").join("fastsh.md");
        assert!(claude_rule.is_file());
        assert!(!t3_config.join("hooks.json").exists());
        assert_eq!(
            fs::read_to_string(codex_dir.join("AGENTS.md.fastsh.bak")).unwrap(),
            "# 自分のルール\n- above\n"
        );

        let mut with_below = fs::read_to_string(&agents_md).unwrap();
        with_below.push_str("- below\n");
        fs::write(&agents_md, &with_below).unwrap();
        run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        let reinstalled = fs::read_to_string(&agents_md).unwrap();
        assert_eq!(reinstalled, with_below);
        assert_eq!(reinstalled.matches(RULE_BLOCK_START).count(), 1);
        assert_eq!(reinstalled.matches(RULE_BLOCK_END).count(), 1);

        run_install_with_opts(&homes, &src_exe, false, None, true, false).unwrap();
        assert!(antigravity_hooks_has_fastsh(&t3_config.join("hooks.json")));

        run_uninstall_with_paths(&homes, false).unwrap();
        let mcp_after: Value = serde_json::from_str(&fs::read_to_string(&t3_mcp).unwrap()).unwrap();
        assert_eq!(mcp_after["mcpServers"]["hindsight"]["command"], "hindsight.exe");
        assert!(mcp_after["mcpServers"].get("fastsh").is_none());
        assert!(!t3_rule.exists());
        assert!(!claude_rule.exists());
        assert!(!antigravity_hooks_has_fastsh(&t3_config.join("hooks.json")));
        assert_eq!(
            fs::read_to_string(&agents_md).unwrap(),
            "# 自分のルール\n- above\n\n- below\n"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn managed_block_restores_original_and_ignores_orphan_marker() {
        let (base, homes) = temp_homes("managed_block");
        let path = homes.user_profile.join("AGENTS.md");

        for original in [
            "",
            "a\n",
            "a\n\n",
            "a\r\nb\r\n",
            "<!-- fastsh:start -->\nkeep\n",
            "```a``` is inline code\n",
            "```md\n<!-- fastsh:start -->\nexample\n<!-- fastsh:end -->\n```\n",
            "\u{FEFF}~~~\r\n<!-- fastsh:start -->\r\n<!-- fastsh:end -->\r\n~~~  \r\n",
            "   ````\n```\n~~~~\n<!-- fastsh:start -->\n<!-- fastsh:end -->\n````\n",
            "    ```md\n\nnormal paragraph\n",
            " - list item\n    ```md\n    <!-- fastsh:start -->\n    <!-- fastsh:end -->\n    ```\n",
            "- item\n\n    ```md\n  <!-- fastsh:start -->\n  example\n  <!-- fastsh:end -->\n    ```\n",
            "    <!-- fastsh:start -->\n    <!-- fastsh:end -->\n",
            "\t<!-- fastsh:start -->\n\t<!-- fastsh:end -->\n",
        ] {
            fs::write(&path, original).unwrap();
            upsert_managed_block(&path, "body").unwrap();
            let installed = fs::read_to_string(&path).unwrap();
            assert!(installed.starts_with(original), "{original:?}");
            upsert_managed_block(&path, "body").unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), installed);
            assert!(remove_managed_block(&path).unwrap());
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
            assert!(!remove_managed_block(&path).unwrap());
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }

        let unclosed = "```\nnever closed\n";
        fs::write(&path, unclosed).unwrap();
        assert!(upsert_managed_block(&path, "body").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), unclosed);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn reinstall_with_no_hooks_removes_only_fastsh_hooks() {
        let (base, homes) = temp_homes("no_hooks_converge");
        let t3_config = homes
            .user_profile
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join("ac0a3dfd")
            .join("config");
        let claude_dir = homes.user_profile.join(".claude");
        fs::create_dir_all(&t3_config).unwrap();
        fs::create_dir_all(&claude_dir).unwrap();

        let t3_hooks = t3_config.join("hooks.json");
        let t3_original = json!({"user-lint": {"PostToolUse": []}});
        fs::write(&t3_hooks, t3_original.to_string()).unwrap();
        let cc_settings = claude_dir.join("settings.json");
        let cc_original = json!({
            "model": "sonnet",
            "hooks": {"PreToolUse": [
                {"matcher": "Edit", "hooks": [{"type": "command", "command": "user-check.sh"}]}
            ]}
        });
        fs::write(&cc_settings, cc_original.to_string()).unwrap();

        let read_json = |p: &Path| serde_json::from_str::<Value>(&fs::read_to_string(p).unwrap()).unwrap();
        let src_exe = std::env::current_exe().unwrap();
        run_install_with_opts(&homes, &src_exe, false, None, true, false).unwrap();
        assert!(antigravity_hooks_has_fastsh(&t3_hooks));
        assert!(claude_settings_has_fastsh(&cc_settings));

        let dry = run_install_with_opts(&homes, &src_exe, true, None, true, true).unwrap();
        for path in [&t3_hooks, &cc_settings] {
            assert!(dry.contains(&format!("would remove fastsh hook from {}", path.display())));
        }
        assert!(antigravity_hooks_has_fastsh(&t3_hooks));
        assert!(claude_settings_has_fastsh(&cc_settings));

        run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert_eq!(read_json(&t3_hooks), t3_original);
        assert_eq!(read_json(&cc_settings), cc_original);

        let again = run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert!(!again.contains("Enforcement Hooks:"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn install_with_rules_backs_up_customized_rule_file() {
        let (base, homes) = temp_homes("rule_backup");
        let rules_dir = homes.user_profile.join(".claude").join("rules");
        fs::create_dir_all(&rules_dir).unwrap();
        let rule = rules_dir.join("fastsh.md");
        let bak = rules_dir.join("fastsh.md.fastsh.bak");
        let bak1 = rules_dir.join("fastsh.md.fastsh.bak.1");
        fs::write(&rule, "# my own tweaks\n").unwrap();

        let src_exe = std::env::current_exe().unwrap();
        run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert_eq!(fs::read_to_string(&rule).unwrap(), AGENT_RULE_CONTENT);
        assert_eq!(fs::read_to_string(&bak).unwrap(), "# my own tweaks\n");

        fs::write(&rule, "# second edit\n").unwrap();
        run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert_eq!(fs::read_to_string(&rule).unwrap(), AGENT_RULE_CONTENT);
        assert_eq!(fs::read_to_string(&bak).unwrap(), "# my own tweaks\n");
        assert_eq!(fs::read_to_string(&bak1).unwrap(), "# second edit\n");

        fs::write(&rule, "# second edit\n").unwrap();
        run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert!(!rules_dir.join("fastsh.md.fastsh.bak.2").exists());

        fs::remove_file(&bak).unwrap();
        fs::write(&rule, "# second edit\n").unwrap();
        run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert!(
            !bak.exists(),
            "matching .fastsh.bak.1 should prevent recreating .fastsh.bak"
        );
        assert_eq!(fs::read_to_string(&rule).unwrap(), AGENT_RULE_CONTENT);

        fs::remove_file(&bak1).unwrap();
        run_install_with_opts(&homes, &src_exe, false, None, true, true).unwrap();
        assert!(!bak.exists(), "unchanged rule file needs no backup");

        let _ = fs::remove_dir_all(&base);
    }
}
