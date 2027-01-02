// crates/locaility-cli/src/cli/cli_pipe.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
/// Rust ignores SIGPIPE, so a closed stdout pipe (for example
/// llm-use status | head -1) turns the next println! into a panic that aborts.
/// Treat a broken pipe as a normal end of output and exit 0.
pub fn install_broken_pipe_handler() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("");
        let broken = msg.contains("failed printing to stdout")
            && (msg.contains("Broken pipe")
                || msg.contains("os error 32")
                || msg.contains("os error 232")
                || msg.contains("pipe is being closed"));
        if broken {
            std::process::exit(0);
        }
        default_hook(info);
    }));
}
