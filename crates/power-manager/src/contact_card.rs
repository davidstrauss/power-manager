//! The contact card: a lost-and-found picture for the charger's screen,
//! with a QR code that adds the owner as a phone contact.
//!
//! The pure parts live here: the saved fields, the vCard in the QR code,
//! the suggestions read from Git's configuration, and the layout of the
//! 240×240 picture. [`render`] draws it with Cairo and Pango.

pub mod render;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The heading a new card starts with.
pub const DEFAULT_HEADING: &str = "If Found, Please Contact";

/// The contact card's fields, saved in `state.json` (on this computer
/// only). Every field has a default, so older state files load.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContactCard {
    /// The Screen Picture group makes a contact card rather than using a
    /// picture file.
    pub selected: bool,
    /// Shown above the name; empty for none.
    pub heading: String,
    /// `None` until the user has had the field: only then may a
    /// suggestion fill it, so a field the user emptied stays empty.
    pub name: Option<String>,
    pub email: Option<String>,
    pub phone: String,
    pub show_name: bool,
    pub show_email: bool,
    pub show_phone: bool,
}

impl Default for ContactCard {
    fn default() -> Self {
        ContactCard {
            selected: false,
            heading: DEFAULT_HEADING.into(),
            name: None,
            email: None,
            phone: String::new(),
            show_name: true,
            show_email: true,
            show_phone: true,
        }
    }
}

impl ContactCard {
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or_default().trim()
    }

    pub fn email(&self) -> &str {
        self.email.as_deref().unwrap_or_default().trim()
    }

    pub fn phone(&self) -> &str {
        self.phone.trim()
    }

    /// What the QR code holds: every field filled in, shown as text or not.
    /// `None` with every field empty.
    pub fn vcard(&self) -> Option<String> {
        vcard(self.name(), self.email(), self.phone())
    }

    /// The text lines drawn above the QR code, from top to bottom.
    pub fn lines(&self) -> Vec<(LineKind, String)> {
        let mut lines = Vec::new();
        let heading = self.heading.trim();
        let mut push = |kind, shown: bool, text: &str| {
            if shown && !text.is_empty() {
                lines.push((kind, text.to_string()));
            }
        };
        push(LineKind::Heading, true, heading);
        push(LineKind::Name, self.show_name, self.name());
        push(LineKind::Detail, self.show_email, self.email());
        push(LineKind::Detail, self.show_phone, self.phone());
        lines
    }
}

// ---------------------------------------------------------------------------
// vCard

/// Escape a vCard 3.0 text value: backslash, comma, semicolon, and newlines.
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

/// A full name as (family name, given names): the last word is taken as
/// the family name; a single word is a given name.
pub fn split_name(full: &str) -> (&str, &str) {
    let full = full.trim();
    match full.rsplit_once(char::is_whitespace) {
        Some((given, family)) => (family, given.trim_end()),
        None => ("", full),
    }
}

/// A minimal vCard 3.0 for the QR code, `None` when every field is empty.
///
/// Every line, `END:VCARD` included, ends in CRLF, as RFC 2426 requires:
/// some phone scanners, iOS among them, are strict about it, and the extra
/// byte per line rarely changes the QR version. No line is folded.
pub fn vcard(name: &str, email: &str, phone: &str) -> Option<String> {
    let (name, email, phone) = (name.trim(), email.trim(), phone.trim());
    if name.is_empty() && email.is_empty() && phone.is_empty() {
        return None;
    }
    let (family, given) = split_name(name);
    // FN may not be empty: without a name, the email or phone stands in.
    let shown = [name, email, phone]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let mut v = String::from("BEGIN:VCARD\r\nVERSION:3.0\r\n");
    v.push_str(&format!("N:{};{};;;\r\n", escape(family), escape(given)));
    v.push_str(&format!("FN:{}\r\n", escape(shown)));
    if !email.is_empty() {
        v.push_str(&format!("EMAIL:{}\r\n", escape(email)));
    }
    if !phone.is_empty() {
        v.push_str(&format!("TEL:{}\r\n", escape(phone)));
    }
    v.push_str("END:VCARD\r\n");
    Some(v)
}

// ---------------------------------------------------------------------------
// Suggestions from Git's configuration

/// `user.name` and `user.email` from a Git configuration file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitUser {
    pub name: Option<String>,
    pub email: Option<String>,
}

impl GitUser {
    /// Fill the fields this one lacks from `other`.
    fn or(self, other: GitUser) -> GitUser {
        GitUser {
            name: self.name.or(other.name),
            email: self.email.or(other.email),
        }
    }
}

/// Read a value after `=`: quotes group, backslash escapes, and `#` or `;`
/// outside quotes start a comment. Unquoted surrounding space is dropped.
fn git_value(raw: &str) -> String {
    let mut out = String::new();
    // Unquoted space is kept only between words.
    let mut pending_space = String::new();
    let mut quoted = false;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push_str(&pending_space);
                pending_space.clear();
                quoted = !quoted;
            }
            '\\' => {
                out.push_str(&pending_space);
                pending_space.clear();
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('b') => {
                        out.pop();
                    }
                    Some(c) => out.push(c),
                    None => {}
                }
            }
            '#' | ';' if !quoted => break,
            c if c.is_whitespace() && !quoted => {
                if !out.is_empty() {
                    pending_space.push(c);
                }
            }
            c => {
                out.push_str(&pending_space);
                pending_space.clear();
                out.push(c);
            }
        }
    }
    out
}

/// The `[user]` section's `name` and `email` in Git configuration `text`
/// (the last value wins, as in Git). Includes are not followed, and other
/// sections, subsections, and comments are skipped.
pub fn parse_git_user(text: &str) -> GitUser {
    let mut user = GitUser::default();
    let mut in_user = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let mut rest = line;
        if let Some(after) = line.strip_prefix('[') {
            let Some((header, tail)) = after.split_once(']') else {
                in_user = false;
                continue;
            };
            // `[user]` only; `[user "x"]` is a subsection.
            in_user = header.trim().eq_ignore_ascii_case("user");
            // A key may follow the header on the same line.
            rest = tail.trim();
            if rest.is_empty() {
                continue;
            }
        }
        if !in_user {
            continue;
        }
        let (key, value) = match rest.split_once('=') {
            Some((k, v)) => (k.trim(), git_value(v)),
            // A key alone is boolean true: no use here.
            None => continue,
        };
        let value = Some(value).filter(|v| !v.trim().is_empty());
        if key.eq_ignore_ascii_case("name") {
            user.name = value;
        } else if key.eq_ignore_ascii_case("email") {
            user.email = value;
        }
    }
    user
}

/// The Git configuration files read, in order: `~/.gitconfig`, then
/// `~/.config/git/config`. Inside the Flatpak `XDG_CONFIG_HOME` is the
/// app's own folder, so the host's is found under the home folder.
pub fn git_config_paths(home: &Path, xdg_config_home: Option<&Path>) -> [PathBuf; 2] {
    let xdg = xdg_config_home
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"));
    [home.join(".gitconfig"), xdg.join("git").join("config")]
}

/// `user.name` and `user.email` from the files at `paths`: each field from
/// the first file that has it.
pub fn read_git_user(paths: &[PathBuf]) -> GitUser {
    paths
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .map(|t| parse_git_user(&t))
        .fold(GitUser::default(), GitUser::or)
}

/// What to put in the empty fields: the name from the account's real name
/// (`real_name`, ignored when unknown), else Git's `user.name`; the email
/// from Git's `user.email`. The phone is never suggested. Fields the user
/// has already had (`Some`, even empty) get nothing.
pub fn suggestions(card: &ContactCard, real_name: Option<&str>, git: &GitUser) -> GitUser {
    let real = real_name
        .map(str::trim)
        .filter(|n| !n.is_empty() && *n != "Unknown");
    GitUser {
        name: card
            .name
            .is_none()
            .then(|| real.map(str::to_string).or_else(|| git.name.clone()))
            .flatten(),
        email: card.email.is_none().then(|| git.email.clone()).flatten(),
    }
}

// ---------------------------------------------------------------------------
// Layout

/// The picture's side, in pixels.
pub const SIDE: u32 = 240;
/// The quiet zone around the QR code, in modules (the standard asks for 4;
/// phones read 2 well, and the white screen around adds more on the sides).
pub const QUIET: u32 = 2;
/// The smallest module size wanted on the screen, in pixels.
pub const MIN_MODULE: u32 = 4;
/// Space above the text, in pixels.
pub const MARGIN: u32 = 6;
/// The text shrinks to no less than this share of its natural size before
/// lines are left out.
pub const MIN_SCALE: f64 = 0.6;

/// What a text line is, for its size and its priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Heading,
    Name,
    /// The email or phone number.
    Detail,
}

impl LineKind {
    /// Natural font size, in pixels.
    pub fn size(self) -> f64 {
        match self {
            LineKind::Heading => 15.0,
            LineKind::Name => 24.0,
            LineKind::Detail => 15.0,
        }
    }

    /// Lines with a lower priority are left out first when space runs out.
    fn priority(self) -> u8 {
        match self {
            LineKind::Heading => 0,
            LineKind::Detail => 1,
            LineKind::Name => 2,
        }
    }
}

/// Where everything goes on the 240×240 picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// Pixels per module.
    pub module: u32,
    /// The top left corner of the QR code's first module (inside the quiet
    /// zone).
    pub qr_x: u32,
    pub qr_y: u32,
    /// The text goes between the top of the picture and this line, which
    /// is the top of the quiet zone.
    pub text_bottom: u32,
    /// The text's size, as a share of its natural size.
    pub scale: f64,
    /// Which of the lines are drawn (some are left out when space runs
    /// out).
    pub kept: Vec<bool>,
}

/// Lay out a QR code `width` modules wide under text `lines`, each a kind
/// (for its priority) and a natural height in pixels. The QR
/// code sits at the bottom, centered, as large as the text allows: the
/// largest module size of at least [`MIN_MODULE`] at which the text fits
/// at [`MIN_SCALE`] or more; failing that, the lowest priority lines are
/// left out. With no text, the QR code fills the picture.
pub fn layout(width: u32, lines: &[(LineKind, f64)]) -> Layout {
    let units = width + 2 * QUIET;
    let max_module = (SIDE / units).max(1);
    let mut kept = vec![true; lines.len()];
    loop {
        let height: f64 = lines
            .iter()
            .zip(&kept)
            .filter(|(_, k)| **k)
            .map(|((_, h), _)| h)
            .sum();
        if height <= 0.0 {
            // No text: centered on the whole picture.
            let block = units * max_module;
            let corner = (SIDE - block.min(SIDE)) / 2 + QUIET * max_module;
            return Layout {
                module: max_module,
                qr_x: corner,
                qr_y: corner,
                text_bottom: 0,
                scale: 1.0,
                kept,
            };
        }
        let fits = (MIN_MODULE.min(max_module)..=max_module)
            .rev()
            .find_map(|m| {
                let block = units * m;
                let room = f64::from(SIDE.saturating_sub(block + MARGIN));
                let scale = (room / height).min(1.0);
                (scale >= MIN_SCALE).then_some((m, scale))
            });
        if let Some((module, scale)) = fits {
            let block = units * module;
            let top = SIDE - block;
            return Layout {
                module,
                qr_x: (SIDE - block) / 2 + QUIET * module,
                qr_y: top + QUIET * module,
                text_bottom: top,
                scale,
                kept,
            };
        }
        // Leave out the lowest priority line still kept (the lower one of
        // equals).
        let drop = kept
            .iter()
            .enumerate()
            .filter(|(_, k)| **k)
            .min_by_key(|(i, _)| (lines[*i].0.priority(), usize::MAX - i))
            .map(|(i, _)| i);
        match drop {
            Some(i) => kept[i] = false,
            None => unreachable!("no text has no height"),
        }
    }
}

/// Error correction for the QR code: M, unless L is needed to keep the
/// modules at [`MIN_MODULE`] or more and every line at [`MIN_SCALE`] or
/// more. `m_width` and `l_width` are the QR code's widths in modules at M
/// (`None` when the data does not fit at M) and at L.
pub fn choose_ec(m_width: Option<u32>, l_width: u32, lines: &[(LineKind, f64)]) -> (Ec, Layout) {
    let good = |l: &Layout| l.module >= MIN_MODULE && l.kept.iter().all(|k| *k);
    if let Some(w) = m_width {
        let l = layout(w, lines);
        if good(&l) {
            return (Ec::M, l);
        }
    }
    let l = layout(l_width, lines);
    match m_width {
        // Neither is good: M if it is no worse.
        Some(w) if !good(&l) => {
            let m = layout(w, lines);
            if m.module >= l.module && m.kept == l.kept {
                return (Ec::M, m);
            }
            (Ec::L, l)
        }
        _ => (Ec::L, l),
    }
}

/// The QR code's error correction level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ec {
    L,
    M,
}

impl Ec {
    pub fn letter(self) -> char {
        match self {
            Ec::L => 'L',
            Ec::M => 'M',
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_vcard_text() {
        assert_eq!(escape(r"a\b,c;d"), r"a\\b\,c\;d");
        assert_eq!(escape("one\ntwo\r\nthree\rfour"), r"one\ntwo\nthree\nfour");
        assert_eq!(escape("Zoë Ñandú"), "Zoë Ñandú");
    }

    #[test]
    fn builds_a_minimal_vcard() {
        assert_eq!(
            vcard("Alex Example", "alex@example.com", "+1 415-555-0132").unwrap(),
            "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Example;Alex;;;\r\nFN:Alex Example\r\n\
             EMAIL:alex@example.com\r\nTEL:+1 415-555-0132\r\nEND:VCARD\r\n"
        );
        // Empty fields are left out; FN is never empty.
        assert_eq!(
            vcard("", " alex@example.com ", "").unwrap(),
            "BEGIN:VCARD\r\nVERSION:3.0\r\nN:;;;;\r\nFN:alex@example.com\r\n\
             EMAIL:alex@example.com\r\nEND:VCARD\r\n"
        );
        assert_eq!(vcard(" ", "", ""), None);
        // Names: the last word is the family name; specials are escaped.
        assert_eq!(
            vcard("Mary Ann van Dyke", "", "1").unwrap().lines().nth(2),
            Some("N:Dyke;Mary Ann van;;;")
        );
        assert_eq!(
            vcard("Cher", "", "").unwrap().lines().nth(2),
            Some("N:;Cher;;;")
        );
        assert_eq!(
            vcard("Smith, Jr; A\\B", "", "").unwrap().lines().nth(3),
            Some(r"FN:Smith\, Jr\; A\\B")
        );
    }

    #[test]
    fn card_text_lines_follow_the_switches() {
        let mut c = ContactCard {
            name: Some("Alex Example".into()),
            email: Some("alex@example.com".into()),
            phone: "+1 415-555-0132".into(),
            ..ContactCard::default()
        };
        assert_eq!(c.lines().len(), 4);
        assert_eq!(c.lines()[0], (LineKind::Heading, DEFAULT_HEADING.into()));
        c.show_email = false;
        c.heading.clear();
        assert_eq!(
            c.lines(),
            [
                (LineKind::Name, "Alex Example".into()),
                (LineKind::Detail, "+1 415-555-0132".into())
            ]
        );
        // The QR code keeps every field, shown or not.
        assert!(c.vcard().unwrap().contains("EMAIL:alex@example.com"));
    }

    #[test]
    fn parses_the_git_user_section() {
        let text = r#"
# a comment
[core]
	editor = vim
	name = not this one
[include]
	path = ~/.gitconfig.local
[user "work"]
	name = Not Me Either
[User]
	Name = "David \"Dave\" Strauss"  # trailing comment
	email = david@example.com ; another
[alias]
	co = checkout
"#;
        assert_eq!(
            parse_git_user(text),
            GitUser {
                name: Some("David \"Dave\" Strauss".into()),
                email: Some("david@example.com".into()),
            }
        );
        // The last value wins; a quoted '#' is kept; empty values count as none.
        let text = "[user]\nname = First\n[user]\nname = Second\nemail = \"a#b@example.com\"\n";
        let u = parse_git_user(text);
        assert_eq!(u.name.as_deref(), Some("Second"));
        assert_eq!(u.email.as_deref(), Some("a#b@example.com"));
        assert_eq!(parse_git_user("[user]\nname =\n").name, None);
        assert_eq!(
            parse_git_user("[user] name = Inline").name.as_deref(),
            Some("Inline")
        );
        assert_eq!(parse_git_user("name = Outside\n"), GitUser::default());
        assert_eq!(
            parse_git_user("[user]\n  name =  Spaced   Out  \n")
                .name
                .as_deref(),
            Some("Spaced   Out")
        );
    }

    #[test]
    fn reads_git_files_in_order() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let [global, xdg] = git_config_paths(home, None);
        assert_eq!(xdg, home.join(".config/git/config"));
        assert_eq!(
            read_git_user(&[global.clone(), xdg.clone()]),
            GitUser::default()
        );
        std::fs::create_dir_all(xdg.parent().unwrap()).unwrap();
        std::fs::write(&xdg, "[user]\nname = Xdg Name\nemail = xdg@example.com\n").unwrap();
        std::fs::write(&global, "[user]\n\temail = home@example.com\n").unwrap();
        assert_eq!(
            read_git_user(&[global, xdg]),
            GitUser {
                name: Some("Xdg Name".into()),
                email: Some("home@example.com".into()),
            }
        );
        let other = Path::new("/elsewhere");
        assert_eq!(
            git_config_paths(home, Some(other))[1],
            Path::new("/elsewhere/git/config")
        );
    }

    #[test]
    fn suggestions_fill_untouched_fields_only() {
        let git = GitUser {
            name: Some("Git Name".into()),
            email: Some("git@example.com".into()),
        };
        let fresh = ContactCard::default();
        let s = suggestions(&fresh, Some("Real Name"), &git);
        assert_eq!(s.name.as_deref(), Some("Real Name"));
        assert_eq!(s.email.as_deref(), Some("git@example.com"));
        // An unknown real name falls back to Git's.
        assert_eq!(
            suggestions(&fresh, Some("Unknown"), &git).name.as_deref(),
            Some("Git Name")
        );
        assert_eq!(
            suggestions(&fresh, None, &git).name.as_deref(),
            Some("Git Name")
        );
        // What the user typed, or emptied, wins.
        let typed = ContactCard {
            name: Some(String::new()),
            email: Some("mine@example.com".into()),
            ..ContactCard::default()
        };
        assert_eq!(
            suggestions(&typed, Some("Real Name"), &git),
            GitUser::default()
        );
    }

    /// The natural line heights of a full card (the sizes plus line gaps).
    fn full_lines() -> Vec<(LineKind, f64)> {
        vec![
            (LineKind::Heading, 19.0),
            (LineKind::Name, 30.0),
            (LineKind::Detail, 19.0),
            (LineKind::Detail, 19.0),
        ]
    }

    fn assert_inside(l: &Layout, width: u32) {
        // The QR code with its quiet zone.
        let block = (width + 2 * QUIET) * l.module;
        let left = l.qr_x - QUIET * l.module;
        let top = l.qr_y - QUIET * l.module;
        assert!(left + block <= SIDE && top + block <= SIDE, "{l:?}");
        assert!(l.text_bottom <= top, "the text stays out of the quiet zone");
    }

    #[test]
    fn layout_keeps_text_off_the_qr_code() {
        // A typical card: version 6 at L is 41 modules wide.
        let l = layout(41, &full_lines());
        assert_eq!(l.module, 4);
        assert!(l.kept.iter().all(|k| *k));
        assert!(l.scale >= MIN_SCALE && l.scale <= 1.0);
        assert_inside(&l, 41);
        assert_eq!(l.text_bottom, SIDE - 45 * 4);
        // The text has the room it is scaled to.
        let height: f64 = full_lines().iter().map(|(_, h)| h * l.scale).sum();
        assert!(height <= f64::from(l.text_bottom - MARGIN) + 1e-9);

        // Short data: a bigger QR code under a name alone.
        let l = layout(25, &[(LineKind::Name, 30.0)]);
        assert!(l.module > 4, "{l:?}");
        assert_inside(&l, 25);

        // Too dense for every line: the heading goes first, then the
        // details from the bottom, and the name last.
        let l = layout(49, &full_lines());
        assert_eq!(l.module, 4);
        assert_eq!(l.kept, [false, true, false, false]);
        assert_inside(&l, 49);
    }

    #[test]
    fn without_text_the_qr_code_fills_the_picture() {
        let l = layout(41, &[]);
        // 45 modules with the quiet zone: 5 px each, 225 px, centered.
        assert_eq!(l.module, 5);
        assert_eq!((l.qr_x, l.qr_y), (7 + 10, 7 + 10));
        assert_inside(&l, 41);
    }

    #[test]
    fn error_correction_is_m_unless_l_is_needed() {
        // Version 7 at M (45 modules) leaves too little room for four lines;
        // version 6 at L (41) does not.
        let (ec, l) = choose_ec(Some(45), 41, &full_lines());
        assert_eq!((ec, l.module), (Ec::L, 4));
        // A short card fits at M.
        let (ec, l) = choose_ec(Some(29), 25, &full_lines());
        assert_eq!(ec, Ec::M);
        assert!(l.module >= MIN_MODULE);
        // No text: M.
        assert_eq!(choose_ec(Some(45), 41, &[]).0, Ec::M);
        // Too long for M.
        assert_eq!(choose_ec(None, 53, &full_lines()).0, Ec::L);
    }
}
