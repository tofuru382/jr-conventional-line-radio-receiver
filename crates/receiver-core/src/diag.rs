//! Notes about the input (start, USB dongle, errors) for whoever runs the
//! app from a terminal: they go to standard error.

/// Writes a note to standard error.
pub fn note(text: impl Into<String>) {
    eprintln!("jr-receiver: {}", text.into());
}
