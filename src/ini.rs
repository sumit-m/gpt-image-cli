//! The INI dialect of gpt-image's files (`models.ini`, `presets.ini`,
//! `config.ini`): `[section]`, `key=value`, `;`/`#` comments.

pub type Fields = Vec<(String, String)>;

fn section_name(line: &str) -> Option<&str> {
    line.trim()
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .map(str::trim)
}

pub fn parse(text: &str) -> Vec<(String, Fields)> {
    let mut sections: Vec<(String, Fields)> = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some(name) = section_name(trimmed) {
            sections.push((name.to_string(), Vec::new()));
        } else if let (Some((key, value)), Some((_, fields))) =
            (trimmed.split_once('='), sections.last_mut())
        {
            fields.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    sections
}

pub fn section<'a>(sections: &'a [(String, Fields)], name: &str) -> Option<&'a Fields> {
    sections
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, fields)| fields)
}

pub fn get<'a>(fields: &'a Fields, key: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty())
        .map(|(_, v)| v.as_str())
}

pub fn list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// `text` with section `name` replaced by `fields` (removed when `None`);
/// every other line, comment and section is kept. A new section goes last.
pub fn replace_section(text: &str, name: &str, fields: Option<&[(&str, String)]>) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let block = fields.map(|fields| {
        let mut lines = vec![format!("[{name}]")];
        lines.extend(fields.iter().map(|(k, v)| format!("{k}={v}")));
        lines
    });
    let mut out: Vec<String> = Vec::new();
    let mut skipping = false;
    let mut placed = false;
    for line in text.trim_start_matches('\u{feff}').lines() {
        if let Some(section) = section_name(line) {
            skipping = section.eq_ignore_ascii_case(name);
            if skipping {
                if let (Some(block), false) = (&block, placed) {
                    out.extend(block.iter().cloned());
                }
                placed = true;
                continue;
            }
        }
        if !skipping {
            out.push(line.to_string());
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    if let (Some(block), false) = (block, placed) {
        if !out.is_empty() {
            out.push(String::new());
        }
        out.extend(block);
    }
    if out.is_empty() {
        return String::new();
    }
    let mut text = out.join(newline);
    text.push_str(newline);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_sections_and_skips_comments() {
        let sections = parse("\u{feff}; c\nstray=1\n[One]\n a = b \nempty=\n[two]\nx=y=z\n");
        assert_eq!(sections.len(), 2);
        let one = section(&sections, "one").unwrap();
        assert_eq!(get(one, "A"), Some("b"));
        assert_eq!(get(one, "empty"), None);
        assert_eq!(get(section(&sections, "two").unwrap(), "x"), Some("y=z"));
        assert_eq!(list(" a, ,b ,"), ["a", "b"]);
    }

    #[test]
    fn a_section_is_replaced_in_place_and_the_rest_is_kept() {
        let text = "; mine\r\n[settings]\r\ntimeout=9\r\n[login]\r\nold=1\r\n[other]\r\nk=v\r\n";
        let fields = [("access-token", "a".to_string())];
        let replaced = replace_section(text, "login", Some(&fields));
        assert_eq!(
            replaced,
            "; mine\r\n[settings]\r\ntimeout=9\r\n[login]\r\naccess-token=a\r\n[other]\r\nk=v\r\n"
        );
        assert_eq!(
            replace_section(&replaced, "LOGIN", None),
            "; mine\r\n[settings]\r\ntimeout=9\r\n[other]\r\nk=v\r\n"
        );
        assert_eq!(
            replace_section("[settings]\nk=v\n\n", "login", Some(&fields)),
            "[settings]\nk=v\n\n[login]\naccess-token=a\n"
        );
        assert_eq!(
            replace_section("", "login", Some(&fields)),
            "[login]\naccess-token=a\n"
        );
        assert_eq!(replace_section("[login]\na=1\n", "login", None), "");
    }
}
