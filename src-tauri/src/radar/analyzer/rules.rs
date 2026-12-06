// Web / framework / AI / MCP detection rules and heuristics.

const NON_HTTP_PORTS: &[u16] = &[
    21, 22, 23, 25, 53, 110, 135, 139, 143, 445, 587, 993, 995, 1433, 1521, 2375, 2376, 3306, 3389,
    5432, 5433, 5672, 5900, 6379, 6443, 9042, 9092, 9300, 11211, 27017, 27018, 27019,
];

const NON_HTTP_KEYWORDS: &[&str] = &[
    "postgres",
    "postmaster",
    "mysqld",
    "mysql",
    "mariadb",
    "redis",
    "valkey",
    "mongod",
    "mongo",
    "sqlservr",
    "mssql",
    "cassandra",
    "rabbitmq",
    "kafka",
    "zookeeper",
    "memcached",
    "clickhouse",
    "cockroach",
    "etcd",
    "sshd",
    "svchost",
    "lsass",
    "wininit",
    "services.exe",
    "system (protected)",
    "spoolsv",
];

const WEB_KEYWORDS: &[&str] = &[
    "vite",
    "next",
    "nuxt",
    "astro",
    "svelte",
    "remix",
    "webpack",
    "parcel",
    "turbopack",
    "esbuild",
    "storybook",
    "nginx",
    "caddy",
    "apache",
    "httpd",
    "traefik",
    "uvicorn",
    "gunicorn",
    "fastapi",
    "django",
    "flask",
    "rails",
    "puma",
    "phoenix",
    "express",
    "fastify",
    "nestjs",
    "hono",
    "http-server",
    "live-server",
    "grafana",
    "kibana",
    "adminer",
    "pgadmin",
    "mailhog",
    "mailpit",
    "jupyter",
    "hugo",
    "trunk",
];

const COMMON_WEB_PORTS: &[u16] = &[
    80, 443, 3000, 3001, 3002, 3003, 3004, 4000, 4173, 4200, 4321, 5000, 5173, 5174, 5175, 8000,
    8080, 8081, 8443, 8888, 9000,
];

/// Determine whether a listening port represents an HTTP/HTTPS web service.
/// Never returns `true` for raw database/TCP sockets or protected OS services.
pub fn classify_is_web_service(
    port: u16,
    process_name: &str,
    command: &str,
    is_protected: bool,
) -> bool {
    if is_protected {
        return false;
    }

    let combined = format!(
        "{} {}",
        process_name.to_ascii_lowercase(),
        command.to_ascii_lowercase()
    );

    if NON_HTTP_PORTS.contains(&port) {
        return false;
    }

    if NON_HTTP_KEYWORDS.iter().any(|kw| combined.contains(kw)) {
        return false;
    }

    if WEB_KEYWORDS.iter().any(|kw| combined.contains(kw)) {
        return true;
    }

    COMMON_WEB_PORTS.contains(&port)
}

/// Identify the dev framework name if a process is a local dev server.
pub fn detect_dev_framework(process_name: &str, command: &str, port: u16) -> Option<String> {
    if NON_HTTP_PORTS.contains(&port) {
        return None;
    }

    let lower_name = process_name.to_ascii_lowercase();
    let lower_cmd = command.to_ascii_lowercase();
    let combined = format!("{lower_name} {lower_cmd}");

    if NON_HTTP_KEYWORDS.iter().any(|kw| combined.contains(kw)) {
        return None;
    }

    if combined.contains("vite") {
        return Some(String::from("Vite"));
    }
    if combined.contains("next-server")
        || combined.contains("next dev")
        || combined.contains("next.js")
    {
        return Some(String::from("Next.js"));
    }
    if combined.contains("svelte-kit") || combined.contains("sveltekit") {
        return Some(String::from("SvelteKit"));
    }
    if combined.contains("nuxt") {
        return Some(String::from("Nuxt"));
    }
    if combined.contains("astro") {
        return Some(String::from("Astro"));
    }
    if combined.contains("remix") {
        return Some(String::from("Remix"));
    }
    if combined.contains("storybook") {
        return Some(String::from("Storybook"));
    }
    if combined.contains("uvicorn") || combined.contains("fastapi") {
        return Some(String::from("FastAPI"));
    }
    if combined.contains("manage.py") || combined.contains("django") {
        return Some(String::from("Django"));
    }
    if combined.contains("flask") {
        return Some(String::from("Flask"));
    }
    if combined.contains("cargo")
        || combined.contains("trunk")
        || combined.contains("actix")
        || combined.contains("axum")
    {
        return Some(String::from("Cargo / Rust"));
    }
    if lower_name.starts_with("bun") {
        return Some(String::from("Bun"));
    }
    if lower_name.starts_with("deno") {
        return Some(String::from("Deno"));
    }
    if lower_name == "node" || lower_name == "node.exe" {
        return Some(String::from("Node.js"));
    }
    if lower_name.starts_with("python") {
        return Some(String::from("Python"));
    }
    if lower_name == "go" || lower_name == "go.exe" || combined.contains("air") {
        return Some(String::from("Go"));
    }
    if combined.contains("rails") || combined.contains("puma") {
        return Some(String::from("Rails"));
    }

    None
}

/// Classification category for AI agents, MCP servers, and local LLM runtimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiMcpCategory {
    McpServer,
    AiAgent,
    AiRuntime,
    LlmRuntime,
}

/// Structured match result for an AI agent, MCP server, or AI runtime process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiMcpMatch {
    pub category: AiMcpCategory,
    pub display_label: String,
}

const ELECTRON_SUBPROCESS_FLAGS: &[&str] = &[
    "--type=renderer",
    "--type=gpu-process",
    "--type=utility",
    "--type=crashpad-handler",
    "--type=zygote",
    "--type=broker",
    "--type=ppapi",
];

const IGNORED_NON_AI_EXES: &[&str] = &[
    "keel",
    "conhost",
    "explorer",
    "svchost",
    "dllhost",
    "taskhostw",
    "searchindexer",
    "runtimebroker",
    "sihost",
    "ctfmon",
    "smartscreen",
    "msedge",
    "msedgewebview2",
    "chrome",
    "firefox",
    "brave",
    "arc",
    "opera",
    "git",
    "cargo",
    "rustc",
    "rust-analyzer",
    "rg",
    "esbuild",
    "tsc",
    "eslint",
    "prettier",
    "powershell",
    "pwsh",
    "antigravity ide",
    "code",
    "code - insiders",
];

const SHELL_WRAPPER_EXES: &[&str] = &["cmd", "sh", "bash", "zsh"];

pub(super) fn exe_stem_lower(process_name: &str) -> String {
    let trimmed = process_name.trim().trim_matches('"').trim_matches('\'');
    let base = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

pub(super) fn tokenize_command_line(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;

    for ch in command.chars() {
        #[allow(
            clippy::match_same_arms,
            reason = "guarded None arms must be evaluated before the unguarded None fallback"
        )]
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => {
                current.push(ch);
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
            }
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            None => {
                current.push(ch);
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

pub(super) fn has_exact_arg(tokens: &[String], target: &str) -> bool {
    tokens.iter().any(|tok| tok.eq_ignore_ascii_case(target))
}

pub(super) fn has_python_module(tokens: &[String], module_name: &str) -> bool {
    tokens
        .windows(2)
        .any(|pair| pair[0] == "-m" && pair[1].eq_ignore_ascii_case(module_name))
}

pub(super) fn token_relevant_segments(token: &str) -> Vec<String> {
    let lower = token.to_ascii_lowercase();
    if !lower.contains('/') && !lower.contains('\\') {
        return vec![lower];
    }

    let parts: Vec<&str> = lower.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    let mut out = Vec::new();

    if let Some(pos) = parts
        .iter()
        .position(|&s| s == "node_modules" || s == "site-packages")
    {
        for seg in parts.iter().skip(pos + 1).take(2) {
            out.push((*seg).to_string());
        }
    }

    for seg in parts.iter().rev().take(2) {
        let s = (*seg).to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }

    out
}

pub(super) fn is_mcp_segment(seg: &str) -> bool {
    if matches!(
        seg,
        "mcp" | "mcp-server" | "mcp_server" | "fastmcp" | "mcp.py" | "mcp.js" | "mcp.ts"
    ) {
        return true;
    }
    if seg.contains("modelcontextprotocol")
        || seg.contains("mcp-server")
        || seg.contains("mcp_server")
        || seg.starts_with("@mcp/")
    {
        return true;
    }
    seg.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .any(|part| {
            part == "mcp"
                || part.starts_with("mcp-")
                || part.starts_with("mcp_")
                || part.ends_with("-mcp")
                || part.ends_with("_mcp")
        })
}

pub(super) fn extract_modelcontextprotocol_pkg(tokens: &[String]) -> Option<String> {
    for tok in tokens {
        let normalized = tok.replace('\\', "/");
        let lower = normalized.to_ascii_lowercase();
        if let Some(idx) = lower.find("@modelcontextprotocol/") {
            let rest = &normalized[idx..];
            let pkg = rest.split('/').take(2).collect::<Vec<_>>().join("/");
            if !pkg.is_empty() {
                return Some(pkg);
            }
        }
    }
    None
}

pub(super) fn extract_generic_mcp_label(exe_stem: &str, tokens: &[String]) -> String {
    for tok in tokens {
        for seg in token_relevant_segments(tok) {
            if is_mcp_segment(&seg) && seg != "mcp" {
                return format!("MCP Server: {seg}");
            }
        }
    }
    if exe_stem.is_empty() {
        String::from("MCP Server")
    } else {
        format!("MCP Server: {exe_stem}")
    }
}

/// Classify a running process as an MCP server, AI coding agent, AI runtime, or local LLM runtime.
/// Filters out protected OS processes, Electron/Chromium helper subprocesses, and unrelated dev tools.
pub fn classify_ai_mcp(
    process_name: &str,
    command: &str,
    is_protected: bool,
) -> Option<AiMcpMatch> {
    if is_protected {
        return None;
    }

    let exe_stem = exe_stem_lower(process_name);
    if IGNORED_NON_AI_EXES.contains(&exe_stem.as_str()) {
        return None;
    }

    let lower_cmd = command.to_ascii_lowercase();
    if ELECTRON_SUBPROCESS_FLAGS
        .iter()
        .any(|flag| lower_cmd.contains(flag))
    {
        return None;
    }

    let tokens = tokenize_command_line(command);

    // 1. Known MCP servers (check specific servers first for clean labels)
    let known_mcp_servers: &[(&str, &str)] = &[
        ("chrome-devtools-mcp", "MCP Server: chrome-devtools-mcp"),
        ("figma-console-mcp", "MCP Server: figma-console-mcp"),
        ("playwright-mcp", "MCP Server: playwright-mcp"),
        ("supabase-mcp", "MCP Server: supabase-mcp"),
        ("figma-mcp", "MCP Server: figma-mcp"),
        ("linear-mcp", "MCP Server: linear-mcp"),
        ("fastmcp", "MCP Server: fastmcp"),
        ("sequential-thinking", "MCP Server: sequential-thinking"),
        ("context7", "MCP Server: context7"),
    ];
    for (needle, label) in known_mcp_servers {
        if exe_stem.contains(needle)
            || tokens
                .iter()
                .flat_map(|t| token_relevant_segments(t))
                .any(|seg| seg.contains(needle))
        {
            return Some(AiMcpMatch {
                category: AiMcpCategory::McpServer,
                display_label: String::from(*label),
            });
        }
    }

    if (exe_stem == "figcraft-cli"
        || tokens
            .first()
            .is_some_and(|t| exe_stem_lower(t) == "figcraft-cli"))
        && (has_exact_arg(&tokens, "mcp") || has_exact_arg(&tokens, "--mcp"))
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::McpServer,
            display_label: String::from("MCP Server: figcraft-cli"),
        });
    }

    if let Some(pkg) = extract_modelcontextprotocol_pkg(&tokens) {
        return Some(AiMcpMatch {
            category: AiMcpCategory::McpServer,
            display_label: format!("MCP Server: {pkg}"),
        });
    }

    // 2. AI Coding Agents & Active Conversations
    if exe_stem == "agy" || tokens.first().is_some_and(|t| exe_stem_lower(t) == "agy") {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Antigravity (agy)"),
        });
    }

    if exe_stem == "claude"
        || exe_stem == "claude-code"
        || tokens.iter().any(|t| {
            let l = t.to_ascii_lowercase();
            l.contains("@anthropic-ai/claude-code")
                || token_relevant_segments(t)
                    .iter()
                    .any(|seg| seg == "claude-code" || seg == "claude")
        })
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Claude Code"),
        });
    }

    if exe_stem == "codex"
        || tokens
            .iter()
            .any(|t| t.to_ascii_lowercase().contains("@openai/codex"))
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Codex CLI"),
        });
    }

    if exe_stem == "gemini"
        || exe_stem == "gemini-cli"
        || tokens.iter().any(|t| {
            let l = t.to_ascii_lowercase();
            l.contains("@google/gemini-cli")
                || token_relevant_segments(t)
                    .iter()
                    .any(|seg| seg == "gemini-cli")
        })
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Gemini CLI"),
        });
    }

    if exe_stem == "aider"
        || has_python_module(&tokens, "aider")
        || tokens.first().is_some_and(|t| exe_stem_lower(t) == "aider")
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Aider"),
        });
    }

    if exe_stem == "opencode"
        || tokens
            .iter()
            .any(|t| t.to_ascii_lowercase().contains("opencode-ai"))
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: OpenCode"),
        });
    }

    if exe_stem == "goose" || exe_stem == "goose-cli" {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Goose"),
        });
    }

    if exe_stem == "copilot"
        || exe_stem == "copilot-agent"
        || exe_stem == "copilot-language-server"
        || tokens.iter().any(|t| {
            let l = t.to_ascii_lowercase();
            l.contains("copilot-language-server") || l.contains("github-copilot")
        })
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: GitHub Copilot"),
        });
    }

    if exe_stem == "cursor-agent"
        || tokens
            .iter()
            .flat_map(|t| token_relevant_segments(t))
            .any(|seg| seg == "cursor-agent")
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Cursor Agent"),
        });
    }

    if exe_stem == "windsurf" {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Windsurf"),
        });
    }

    if exe_stem == "orca-server" || exe_stem == "orca" {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiAgent,
            display_label: String::from("AI Agent: Orca Agent"),
        });
    }

    // 3. AI & Local LLM Runtimes
    if exe_stem.starts_with("language_server_windows")
        || exe_stem.starts_with("language_server_linux")
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::AiRuntime,
            display_label: String::from("AI Runtime: Antigravity Language Server"),
        });
    }

    if exe_stem == "ollama"
        || exe_stem == "ollama_llama_server"
        || tokens
            .first()
            .is_some_and(|t| exe_stem_lower(t) == "ollama")
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::LlmRuntime,
            display_label: String::from("LLM Runtime: Ollama"),
        });
    }

    if exe_stem == "lmstudio" || exe_stem == "lm-studio" || exe_stem == "lms" {
        return Some(AiMcpMatch {
            category: AiMcpCategory::LlmRuntime,
            display_label: String::from("LLM Runtime: LM Studio"),
        });
    }

    if exe_stem == "llama-server" || exe_stem == "llama-cli" {
        return Some(AiMcpMatch {
            category: AiMcpCategory::LlmRuntime,
            display_label: String::from("LLM Runtime: llama.cpp"),
        });
    }

    if exe_stem == "vllm" || has_python_module(&tokens, "vllm") {
        return Some(AiMcpMatch {
            category: AiMcpCategory::LlmRuntime,
            display_label: String::from("LLM Runtime: vLLM"),
        });
    }

    // 4. Generic MCP server fallback (path-segment aware to avoid workspace-dir false positives)
    if is_mcp_segment(&exe_stem)
        || tokens
            .iter()
            .flat_map(|t| token_relevant_segments(t))
            .any(|seg| is_mcp_segment(&seg))
    {
        return Some(AiMcpMatch {
            category: AiMcpCategory::McpServer,
            display_label: extract_generic_mcp_label(&exe_stem, &tokens),
        });
    }

    None
}

/// Detect whether a running process is an AI agent, MCP server, or local LLM runtime.
pub fn is_mcp_process(process_name: &str, command: &str, is_protected: bool) -> bool {
    classify_ai_mcp(process_name, command, is_protected).is_some()
}

pub(super) fn is_shell_wrapper_exe(process_name: &str) -> bool {
    let stem = exe_stem_lower(process_name);
    SHELL_WRAPPER_EXES.contains(&stem.as_str())
}

pub(super) fn is_package_runner_wrapper(process_name: &str, command: &str) -> bool {
    let stem = exe_stem_lower(process_name);
    if !matches!(stem.as_str(), "node" | "bun" | "deno" | "uv" | "uvx") {
        return false;
    }
    let lower = command.to_ascii_lowercase();
    lower.contains("npx-cli.js")
        || lower.contains("npm-cli.js")
        || lower.contains("bunx")
        || lower.contains("pnpx")
}
