//! The user's language for the texts this crate shows. They are written in Turkish, as the app's are, and go through the
//! translator the app sets at start (`rustyfiles`: its `i18n::t`, which also knows their English). Without one (tests, the Mac
//! app until it sets its own) a text stays as written.
//!
//! WHY (issue 1225): the shared crates wrote their messages in Turkish with no way into the app's translations, so an archive
//! error reached an Italian user in Turkish.
//!
//! A text with a value in it is written with a named placeholder and filled after the translation, so that each language can
//! put the value where its grammar wants it: `tr("Klasör oluşturulamadı: {path}").replace("{path}", &p)`.

use std::sync::OnceLock;

static TRANSLATOR: OnceLock<fn(&'static str) -> &'static str> = OnceLock::new();

/// Sets the translator once (later calls are ignored).
pub fn set_translator(f: fn(&'static str) -> &'static str) {
    let _ = TRANSLATOR.set(f);
}

/// `text` in the user's language.
pub fn tr(text: &'static str) -> &'static str {
    TRANSLATOR.get().map_or(text, |f| f(text))
}
