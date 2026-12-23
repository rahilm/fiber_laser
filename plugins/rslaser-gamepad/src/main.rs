//! Standalone `rslaser-gamepad-addon` executable speaking the `native-ipc` JSONL protocol.

fn main() {
    let code = rslaser_plugin_gamepad::ipc_addon::run_stdio_addon();
    std::process::exit(code);
}
