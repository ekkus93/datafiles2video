//! Cleaning file names taken from a manifest (SPEC §13.4).

const FALLBACK: &str = "df2v-output";
const MAX_LEN: usize = 255;
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Turn an untrusted file name into a safe single path component.
///
/// Keeps only the part after the last `/` or `\`, removes control characters
/// and `<>:"/\|?*`, trims trailing dots and spaces (and leading spaces),
/// replaces empty / `.` / `..` results with `df2v-output`, prefixes `_` to
/// Windows reserved device names (with or without extension), and caps the
/// result at 255 bytes on a char boundary.
pub fn sanitize_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c))
        .collect();
    let mut s = cleaned
        .trim_start_matches(' ')
        .trim_end_matches(['.', ' '])
        .to_string();
    if s.is_empty() {
        return FALLBACK.to_string();
    }
    let stem = s.split('.').next().unwrap_or("").trim_end_matches(' ');
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        s.insert(0, '_');
    }
    if s.len() > MAX_LEN {
        let mut end = MAX_LEN;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        // Truncation may expose trailing dots/spaces again.
        let t = s.trim_end_matches(['.', ' ']).len();
        s.truncate(t);
        if s.is_empty() {
            return FALLBACK.to_string();
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_unchanged() {
        assert_eq!(sanitize_file_name("report.pdf"), "report.pdf");
        assert_eq!(sanitize_file_name("a b.tar.gz"), "a b.tar.gz");
        assert_eq!(sanitize_file_name(".hidden"), ".hidden");
        assert_eq!(sanitize_file_name("файл.txt"), "файл.txt");
    }

    #[test]
    fn keeps_final_component() {
        assert_eq!(sanitize_file_name("a/b/c.txt"), "c.txt");
        assert_eq!(sanitize_file_name("a\\b\\c.txt"), "c.txt");
        assert_eq!(sanitize_file_name("a/b\\c.txt"), "c.txt");
        assert_eq!(sanitize_file_name("/abs/path.bin"), "path.bin");
        assert_eq!(sanitize_file_name("C:\\Users\\x\\f.txt"), "f.txt");
    }

    #[test]
    fn path_traversal() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("..\\..\\windows\\system32"), "system32");
        assert_eq!(sanitize_file_name("../.."), FALLBACK);
        assert_eq!(sanitize_file_name("foo/.."), FALLBACK);
        assert_eq!(sanitize_file_name("foo/"), FALLBACK);
    }

    #[test]
    fn strips_invalid_and_control_chars() {
        assert_eq!(sanitize_file_name("a<b>c:d\"e|f?g*h.txt"), "abcdefgh.txt");
        assert_eq!(sanitize_file_name("a\u{0}b\nc\td\u{7f}.txt"), "abcd.txt");
        assert_eq!(sanitize_file_name("???"), FALLBACK);
    }

    #[test]
    fn dot_and_empty() {
        assert_eq!(sanitize_file_name(""), FALLBACK);
        assert_eq!(sanitize_file_name("."), FALLBACK);
        assert_eq!(sanitize_file_name(".."), FALLBACK);
        assert_eq!(sanitize_file_name("..."), FALLBACK);
        assert_eq!(sanitize_file_name("   "), FALLBACK);
    }

    #[test]
    fn trims_trailing_dots_and_spaces() {
        assert_eq!(sanitize_file_name("name. . "), "name");
        assert_eq!(sanitize_file_name("name.txt."), "name.txt");
        assert_eq!(sanitize_file_name("  name"), "name");
    }

    #[test]
    fn reserved_names() {
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name("Com1.tar.gz"), "_Com1.tar.gz");
        assert_eq!(sanitize_file_name("lpt9"), "_lpt9");
        assert_eq!(sanitize_file_name("CON "), "_CON");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
        assert_eq!(sanitize_file_name("COM10"), "COM10");
    }

    #[test]
    fn length_cap_on_char_boundary() {
        let long = "a".repeat(400);
        assert_eq!(sanitize_file_name(&long).len(), 255);
        let out = sanitize_file_name(&"é".repeat(200));
        assert_eq!(out.len(), 254);
        assert!(out.chars().all(|c| c == 'é'));
        let s = format!("{}€", "a".repeat(254));
        assert_eq!(sanitize_file_name(&s), "a".repeat(254));
    }

    #[test]
    fn truncation_does_not_leave_trailing_dot() {
        let s = format!("{}.b", "a".repeat(254));
        assert_eq!(sanitize_file_name(&s), "a".repeat(254));
    }

    #[test]
    fn output_is_always_safe() {
        for input in [
            "a/../b",
            "..\\x",
            "<>",
            "COM1.",
            "x\u{1}",
            "con.",
            "\\\\srv\\sh",
        ] {
            let o = sanitize_file_name(input);
            assert!(!o.is_empty() && o != "." && o != "..");
            assert!(!o.contains(['/', '\\', ':']));
        }
    }
}
