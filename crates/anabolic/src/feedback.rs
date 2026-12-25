// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Where a problem is reported: the project's bug form on GitHub, opened in
//! the browser with what the form asks of every report already filled in
//! (this version, the system's, the rights Anabolic runs with). Nothing
//! else goes into the link, and nothing is posted until its reader does.

const FORM: &str = "https://github.com/RaptorTwentyOne/Anabolic/issues/new?template=bug.yml";

/// Questions and ideas: not everything is a bug.
pub const DISCUSSIONS: &str = "https://github.com/RaptorTwentyOne/Anabolic/discussions";

/// What the button says, and what it does.
pub const REPORT: &str = "Report a problem";
pub const REPORT_ABOUT: &str = "Opens the bug form on GitHub in your browser, with this version, \
                                the system's and the rights Anabolic runs with filled in. \
                                Questions and ideas go to the discussions.";

/// The bug form's address. `system`: the operating system's name and
/// build, when it could be read.
pub fn bug_form(system: Option<&str>, elevated: bool) -> String {
    // The form's own words for its "Rights" choice.
    let rights = if elevated {
        "As an administrator (on Linux, with full access)"
    } else {
        "Without"
    };
    let mut url = format!(
        "{FORM}&version={}&rights={}",
        encoded(env!("CARGO_PKG_VERSION")),
        encoded(rights)
    );
    if let Some(system) = system {
        url.push_str("&system=");
        url.push_str(&encoded(system));
    }
    url
}

/// Percent-encoded for a query's value.
fn encoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_opens_with_what_every_report_needs() {
        let url = bug_form(Some("Windows 11 Pro 26H2 (build 26300.10251)"), true);
        assert!(url.starts_with(
            "https://github.com/RaptorTwentyOne/Anabolic/issues/new?template=bug.yml&version="
        ));
        assert!(url.contains(concat!("&version=", env!("CARGO_PKG_VERSION"), "&")));
        assert!(
            url.ends_with("&system=Windows%2011%20Pro%2026H2%20%28build%2026300.10251%29"),
            "{url}"
        );
        assert!(url.contains(
            "&rights=As%20an%20administrator%20%28on%20Linux%2C%20with%20full%20access%29"
        ));
        // Without the system's name the form asks for it.
        let url = bug_form(None, false);
        assert!(url.ends_with("&rights=Without"), "{url}");
        // Letters outside ASCII go byte by byte.
        assert_eq!(encoded("Türkçe é"), "T%C3%BCrk%C3%A7e%20%C3%A9");
    }

    /// The form's fields are filled by their ids, and its choice of rights
    /// by its exact words: a form that changes them would open empty.
    #[test]
    fn the_bug_form_still_has_the_fields_the_link_fills() {
        let form = include_str!("../../../.github/ISSUE_TEMPLATE/bug.yml");
        for id in ["id: version", "id: system", "id: rights"] {
            assert!(form.contains(id), "the form has no {id}");
        }
        for choice in [
            "As an administrator (on Linux, with full access)",
            "- Without",
        ] {
            assert!(form.contains(choice), "the form has no choice {choice:?}");
        }
    }
}
