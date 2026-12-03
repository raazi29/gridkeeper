// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Status line helper mode (`--gk-statusline`, run by Claude Code for the cost meter): handled before
    // anything Tauri-related, so it starts no window, no logging and no single-instance check.
    // In release this is a GUI-subsystem exe; the stdin/stdout pipes Claude Code passes still work.
    if let Some(code) = gridkeeper_lib::meter::helper::main_from_env() {
        std::process::exit(code);
    }
    // Hook helper mode (`--gk-hook <event>`, run by Claude Code for exact pane status): same rules, never
    // prints, always exits 0.
    if let Some(code) = gridkeeper_lib::meter::hooks::main_from_env() {
        std::process::exit(code);
    }
    // Heavy-command gate (`--gk-gate`, a synchronous PreToolUse hook): waits while memory is short or
    // another build / test just started, then exits 0. Never prints.
    if let Some(code) = gridkeeper_lib::meter::gate::main_from_env() {
        std::process::exit(code);
    }
    // Agent browser MCP helper (`--gk-mcp-browser`, started by Claude Code / Codex as a stdio MCP server):
    // forwards tool calls to the running Gridkeeper over its per-user pipe; no window, no Tauri.
    if let Some(code) = gridkeeper_lib::agent_browser::mcp::main_from_env() {
        std::process::exit(code);
    }
    // Built-binary smoke test (`--gk-self-test`, run by CI): data folder, default shell in a PTY,
    // process containment; prints a report and exits. `--gk-self-test-gui` goes through run().
    if let Some(code) = gridkeeper_lib::selftest::main_from_env() {
        std::process::exit(code);
    }
    gridkeeper_lib::run()
}
