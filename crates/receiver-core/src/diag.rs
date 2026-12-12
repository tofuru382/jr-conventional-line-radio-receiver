//! Notes about the input (start, USB dongle, errors, every channel losing
//! sync): they go to standard error for whoever runs the app from a
//! terminal, and the latest [`KEPT`] are kept with their time (UTC) for
//! [`history`]. On a phone standard error goes nowhere, so the history is
//! written next to each diagnostic IQ capture (see `Session::capture_iq`).

use std::collections::VecDeque;
use std::sync::Mutex;

/// Notes kept for [`history`].
const KEPT: usize = 2000;
static HISTORY: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Writes a note to standard error and keeps it for [`history`].
pub fn note(text: impl Into<String>) {
    let text = text.into();
    eprintln!("jr-receiver: {text}");
    let line = format!("{} {text}", now("%Y-%m-%dT%H:%M:%S%.3fZ"));
    let mut kept = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    kept.push_back(line);
    while kept.len() > KEPT {
        kept.pop_front();
    }
}

/// The time now (UTC) in a chrono `format`.
pub fn now(format: &str) -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    chrono::DateTime::from_timestamp(t.as_secs() as i64, t.subsec_nanos())
        .unwrap_or_default()
        .format(format)
        .to_string()
}

/// The kept notes, oldest first, one per line.
pub fn history() -> String {
    let kept = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    for line in kept.iter() {
        text.push_str(line);
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn notes_are_kept_with_their_time_and_only_the_latest() {
        let marker = format!("diag-test-{}", std::process::id());
        for i in 0..super::KEPT + 5 {
            super::note(format!("{marker} {i}"));
        }
        let history = super::history();
        let mine: Vec<&str> = history.lines().filter(|l| l.contains(&marker)).collect();
        assert!(mine.len() <= super::KEPT);
        assert!(mine
            .last()
            .unwrap()
            .ends_with(&format!("{marker} {}", super::KEPT + 4)));
        assert!(!history.contains(&format!("{marker} 0\n")));
        // 2026-12-12T01:02:03.456Z note
        let line = mine.last().unwrap();
        assert_eq!(&line[10..11], "T");
        assert_eq!(&line[23..25], "Z ");
    }
}
