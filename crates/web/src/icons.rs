//! Inline SVG icons (Lucide-style, 24×24 stroke icons).

const PATHS: &[(&str, &str)] = &[
    ("plus", r#"<path d="M5 12h14"/><path d="M12 5v14"/>"#),
    ("search", r#"<circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/>"#),
    ("x", r#"<path d="M18 6 6 18"/><path d="m6 6 12 12"/>"#),
    ("menu", r#"<path d="M4 6h16"/><path d="M4 12h16"/><path d="M4 18h16"/>"#),
    ("chevronRight", r#"<path d="m9 18 6-6-6-6"/>"#),
    ("chevronDown", r#"<path d="m6 9 6 6 6-6"/>"#),
    ("sparkles", r#"<path d="m12 3-1.7 5.1a2 2 0 0 1-1.2 1.2L4 11l5.1 1.7a2 2 0 0 1 1.2 1.2L12 19l1.7-5.1a2 2 0 0 1 1.2-1.2L20 11l-5.1-1.7a2 2 0 0 1-1.2-1.2Z"/><path d="M5 3v4"/><path d="M3 5h4"/><path d="M19 17v4"/><path d="M17 19h4"/>"#),
    ("copy", r#"<rect width="13" height="13" x="9" y="9" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/>"#),
    ("check", r#"<path d="M20 6 9 17l-5-5"/>"#),
    ("table", r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 9h18"/><path d="M3 15h18"/><path d="M9 3v18"/><path d="M15 3v18"/>"#),
    ("paperclip", r#"<path d="m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48"/>"#),
    ("listChecks", r#"<path d="m3 17 2 2 4-4"/><path d="m3 7 2 2 4-4"/><path d="M13 6h8"/><path d="M13 12h8"/><path d="M13 18h8"/>"#),
    ("pin", r#"<path d="M12 17v5"/><path d="M9 10.8a2 2 0 0 1-1.1 1.8l-1.8.9A2 2 0 0 0 5 15.2V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.8a2 2 0 0 0-1.1-1.8l-1.8-.9A2 2 0 0 1 15 10.8V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1Z"/>"#),
    ("pencil", r#"<path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/><path d="m15 5 4 4"/>"#),
    ("trash", r#"<path d="M3 6h18"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/><path d="M10 11v6"/><path d="M14 11v6"/>"#),
    ("more", r#"<circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/><circle cx="5" cy="12" r="1"/>"#),
    ("cloud", r#"<path d="M17.5 19H9a7 7 0 1 1 6.7-9h1.8a4.5 4.5 0 1 1 0 9Z"/>"#),
    ("cloudOff", r#"<path d="M9 19H6.5a4.5 4.5 0 0 1-.7-8.9"/><path d="M17.5 19H15"/><path d="M18.5 10.5a4.5 4.5 0 0 1 2.7 7.2"/><path d="m2 2 20 20"/><path d="M7.7 7.7A7 7 0 0 1 20 12"/>"#),
    ("refresh", r#"<path d="M21 12a9 9 0 1 1-3.2-6.9"/><path d="M21 3v5h-5"/>"#),
    ("fileText", r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 9H8"/><path d="M16 13H8"/><path d="M16 17H8"/>"#),
    ("download", r#"<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m7 10 5 5 5-5"/><path d="M12 15V3"/>"#),
    ("link", r#"<path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7"/><path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7"/>"#),
    ("smartphone", r#"<rect width="14" height="20" x="5" y="2" rx="2"/><path d="M12 18h.01"/>"#),
    ("laptop", r#"<path d="M20 16V7a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v9"/><path d="M4 16h16"/><path d="m4 16 1.3 2.6a1 1 0 0 0 .9.5h11.6a1 1 0 0 0 .9-.5L20 16"/>"#),
    ("lock", r#"<rect width="18" height="11" x="3" y="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>"#),
    ("clock", r#"<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>"#),
    ("lightbulb", r#"<path d="M15 14c.2-1 .7-1.7 1.5-2.5A5.5 5.5 0 1 0 7.5 11.5c.8.8 1.3 1.5 1.5 2.5"/><path d="M9 18h6"/><path d="M10 22h4"/>"#),
    ("bookOpen", r#"<path d="M2 3h6a4 4 0 0 1 4 4v14a3 3 0 0 0-3-3H2z"/><path d="M22 3h-6a4 4 0 0 0-4 4v14a3 3 0 0 1 3-3h7z"/>"#),
    ("arrowUpRight", r#"<path d="M7 17 17 7"/><path d="M7 7h10v10"/>"#),
    ("tag", r#"<path d="M12.6 2.6A2 2 0 0 0 11.2 2H4a2 2 0 0 0-2 2v7.2a2 2 0 0 0 .6 1.4l8.8 8.8a2 2 0 0 0 2.8 0l6.6-6.6a2 2 0 0 0 0-2.8Z"/><circle cx="7.5" cy="7.5" r=".5" fill="currentColor"/>"#),
    ("wifi", r#"<path d="M5 12.5a10 10 0 0 1 14 0"/><path d="M8.5 16a5 5 0 0 1 7 0"/><path d="M2 9a15 15 0 0 1 20 0"/><circle cx="12" cy="20" r=".5" fill="currentColor"/>"#),
    ("circleCheck", r#"<circle cx="12" cy="12" r="9"/><path d="m8.5 12 2.5 2.5 4.5-5"/>"#),
    ("circleAlert", r#"<circle cx="12" cy="12" r="9"/><path d="M12 8v5"/><path d="M12 16h.01"/>"#),
    ("arrowRight", r#"<path d="M5 12h14"/><path d="m13 6 6 6-6 6"/>"#),
];

/// An inline SVG icon string. Unknown names render an empty SVG, like the old
/// `icons.js` did.
pub fn icon(name: &str, size: u32, class_name: &str) -> String {
    let paths = PATHS.iter().find(|(key, _)| *key == name).map(|(_, paths)| *paths).unwrap_or("");
    format!(
        r#"<svg class="icon {class_name}" width="{size}" height="{size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{paths}</svg>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_known_and_unknown_icons() {
        let plus = icon("plus", 16, "");
        assert!(plus.contains(r#"width="16""#));
        assert!(plus.contains(r#"<path d="M5 12h14"/>"#));
        let unknown = icon("nope", 18, "extra");
        assert!(unknown.contains(r#"class="icon extra""#));
        assert!(!unknown.contains("<path"));
    }
}
