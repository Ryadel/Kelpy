//! A panic noted in `logs/kelpy.log`: behind the TUI, or with Kelpy run as a service, what Rust prints on stderr is
//! seen by nobody, and a panic in the task of a connection, such as a minion client's, only cuts the connection.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use kelpy_common::{unix_now, utc};

/// The longest message noted.
const MAX_MESSAGE: usize = 300;

/// From now on, a panic is also noted, with when, where and why, in the file at `log`. What Rust prints stays. Once a
/// process: called again, it changes nothing.
pub fn note_in(log: PathBuf) {
    static NOTING: std::sync::Once = std::sync::Once::new();
    NOTING.call_once(|| note(log));
}

fn note(log: PathBuf) {
    let printed = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let place = info
            .location()
            .map(|place| format!("{}:{}", place.file(), place.line()))
            .unwrap_or_default();
        let thread = std::thread::current();
        let line = format!(
            "{} panic in thread {} at {place}: {}\n",
            utc(unix_now()),
            thread.name().unwrap_or("unnamed"),
            shown(&message)
        );
        if let Some(folder) = log.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&log) {
            let _ = file.write_all(line.as_bytes());
        }
        printed(info);
    }));
}

/// `message` as noted: what Rust quotes between backticks, which can be the data at hand (a secret too), is left out;
/// control characters become `?`; past [`MAX_MESSAGE`] characters it is cut.
fn shown(message: &str) -> String {
    let mut shown = String::new();
    for (index, part) in message.split('`').enumerate() {
        shown.push_str(if index % 2 == 0 { part } else { "…" });
    }
    let mut shown: String = shown
        .chars()
        .map(|char| if char.is_control() { '?' } else { char })
        .take(MAX_MESSAGE)
        .collect();
    if message.chars().count() > MAX_MESSAGE {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_panic_quotes_is_left_out() {
        assert_eq!(
            shown(
                "byte index 3 is not a char boundary; it is inside 'à' (bytes 2..4) of `my password`"
            ),
            "byte index 3 is not a char boundary; it is inside 'à' (bytes 2..4) of …"
        );
        assert_eq!(shown("two\nlines"), "two?lines");
        assert_eq!(shown(&"x".repeat(400)).chars().count(), MAX_MESSAGE + 1);
    }
}
