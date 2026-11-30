//! Apply one unified diff at its stated line numbers with exact context.

use crate::DaemonError;

pub(super) fn apply(source: &str, diff: &str, path: &str) -> Result<String, DaemonError> {
    let mut lines = diff.split_inclusive('\n').peekable();
    for (prefix, directory) in [("--- ", "a/"), ("+++ ", "b/")] {
        let matches_path = lines
            .next()
            .and_then(|line| line.trim_end_matches('\n').strip_prefix(prefix))
            .is_some_and(|name| name == path || name.strip_prefix(directory) == Some(path));
        if !matches_path {
            return Err("Expected unified diff headers naming the file being edited".into());
        }
    }
    let mut original = source.split_inclusive('\n').peekable();
    let mut text = String::new();
    let (mut source_line, mut output_line) = (0, 0);
    let mut changed = false;
    while let Some(header) = lines.next() {
        let (old, new) = hunk(header)?;
        if old.start < source_line {
            return Err("Diff hunks overlap or are out of order".into());
        }
        if old.start > source_line && !text.is_empty() && !text.ends_with('\n') {
            return Err("Diff writes past a line without a newline".into());
        }
        for _ in source_line..old.start {
            text.push_str(
                original
                    .next()
                    .ok_or("Hunk starts past the end of the file")?,
            );
            output_line += 1;
        }
        source_line = old.start;
        if output_line != new.start {
            return Err("Incorrect output line number in diff hunk".into());
        }
        let mut removed = 0;
        let mut added = 0;
        while removed < old.count || added < new.count {
            let line = lines.next().ok_or("Incomplete unified diff hunk")?;
            if !line.ends_with('\n') {
                return Err("Diff lines must end with a newline".into());
            }
            let (kind, mut content) = line.split_at_checked(1).ok_or("Invalid diff line")?;
            if lines
                .peek()
                .is_some_and(|line| line.trim_end_matches('\n') == "\\ No newline at end of file")
            {
                lines.next();
                content = content.trim_end_matches('\n');
                if content.is_empty() {
                    return Err("Invalid empty line without a newline".into());
                }
            }
            if matches!(kind, " " | "-") {
                if original.next() != Some(content) {
                    return Err(
                        format!("Diff does not match file at line {}", source_line + 1).into(),
                    );
                }
                removed += 1;
                source_line += 1;
            }
            if matches!(kind, " " | "+") {
                if !text.is_empty() && !text.ends_with('\n') {
                    return Err("Diff writes past a line without a newline".into());
                }
                text.push_str(content);
                added += 1;
                output_line += 1;
            }
            if !matches!(kind, " " | "-" | "+") || removed > old.count || added > new.count {
                return Err("Invalid lines or counts in unified diff hunk".into());
            }
            changed |= kind != " ";
        }
    }
    if !changed {
        return Err("The unified diff contains no changes".into());
    }
    if original.peek().is_some() && !text.is_empty() && !text.ends_with('\n') {
        return Err("Diff writes past a line without a newline".into());
    }
    text.extend(original);
    Ok(text)
}

struct Range {
    start: usize,
    count: usize,
}

fn hunk(line: &str) -> Result<(Range, Range), DaemonError> {
    let (ranges, _) = line
        .strip_prefix("@@ ")
        .and_then(|line| line.split_once(" @@"))
        .ok_or("Expected a unified diff hunk header")?;
    let (old, new) = ranges.split_once(' ').ok_or("Missing diff hunk ranges")?;
    Ok((range(old, '-')?, range(new, '+')?))
}

fn range(text: &str, prefix: char) -> Result<Range, DaemonError> {
    let text = text.strip_prefix(prefix).ok_or("Invalid diff hunk range")?;
    let (start, count) = text.split_once(',').unwrap_or((text, "1"));
    let start: usize = start.parse()?;
    let count: usize = count.parse()?;
    let start = if count == 0 {
        start
    } else {
        start
            .checked_sub(1)
            .ok_or("Invalid diff hunk line number")?
    };
    Ok(Range { start, count })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_multiple_hunks_and_preserves_missing_final_newline() {
        let source = "one\ntwo\nthree\nfour";
        let patch = "--- a/file\n+++ b/file\n@@ -1,2 +1,3 @@\n one\n+new\n two\n@@ -4 +5 @@\n-four\n\\ No newline at end of file\n+last\n\\ No newline at end of file\n";
        assert_eq!(
            apply(source, patch, "file").unwrap(),
            "one\nnew\ntwo\nthree\nlast"
        );
        assert!(apply(&source.replace("two", "TWO"), patch, "file").is_err());
        assert!(apply(source, &patch.replace("+5", "+7"), "file").is_err());
        assert!(apply(source, patch, "other").is_err());
        assert!(apply(source, &format!("{patch}{patch}"), "file").is_err());
    }

    #[test]
    fn supports_empty_files() {
        assert_eq!(
            apply("", "--- file\n+++ file\n@@ -0,0 +1 @@\n+new\n", "file").unwrap(),
            "new\n"
        );
        assert_eq!(
            apply("old\n", "--- file\n+++ file\n@@ -1 +0,0 @@\n-old\n", "file").unwrap(),
            ""
        );
    }
}
