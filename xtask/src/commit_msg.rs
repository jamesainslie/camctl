//! The commit message rule `.githooks/commit-msg` enforces through
//! `cargo xtask commit-msg`: a Conventional Commits subject.

use std::path::Path;

use anyhow::{Context, Result, bail};

/// The commit types the repository uses. Release commits are
/// `chore(release): vX.Y.Z` (`cargo xtask release`) and tap updates
/// `chore(brew): ...`.
pub const TYPES: [&str; 11] = [
    "feat", "fix", "docs", "style", "refactor", "perf", "test", "build", "ci", "chore", "revert",
];

/// Subjects git writes itself, which keep their own form: merges, reverts
/// and the `--fixup` and `--squash` commits that `git rebase --autosquash`
/// folds away.
const GIT_PREFIXES: [&str; 5] = ["Merge ", "Revert \"", "fixup! ", "squash! ", "amend! "];

/// Check a commit message as git hands it to the commit-msg hook: the
/// subject, its first line that is neither blank nor a `#` comment, must
/// read `type(scope)!: summary`, with the scope and `!` optional. An empty
/// message passes, so git reports it in its own words.
pub fn check(message: &str) -> Result<(), String> {
    let Some(subject) = message
        .lines()
        .map(str::trim_end)
        .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
    else {
        return Ok(());
    };
    if GIT_PREFIXES.iter().any(|p| subject.starts_with(p)) {
        return Ok(());
    }
    check_subject(subject).map_err(|problem| {
        format!(
            "the commit subject {subject:?} is not a Conventional Commit: {problem}.\n\
             Write it as type(scope)!: summary, where the scope and ! are optional \
             and type is one of {}.",
            TYPES.join(", ")
        )
    })
}

/// The commit-msg hook: check the message git wrote to `file`.
pub fn hook(file: &Path) -> Result<()> {
    let message = std::fs::read_to_string(file)
        .with_context(|| format!("could not read {}", file.display()))?;
    if let Err(problem) = check(&message) {
        bail!("{problem}");
    }
    Ok(())
}

fn check_subject(subject: &str) -> Result<(), String> {
    let Some((head, summary)) = subject.split_once(':') else {
        return Err("it has no `type: ` before the summary".to_owned());
    };
    let head = head.strip_suffix('!').unwrap_or(head);
    let (kind, scope) = match head.split_once('(') {
        Some((kind, rest)) => {
            let scope = rest
                .strip_suffix(')')
                .ok_or_else(|| "its scope is not closed with `)`".to_owned())?;
            (kind, Some(scope))
        }
        None => (head, None),
    };
    if !TYPES.contains(&kind) {
        return Err(format!("{kind:?} is not a known type"));
    }
    if let Some(scope) = scope {
        let well_formed = !scope.is_empty()
            && scope
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ','));
        if !well_formed {
            return Err(format!(
                "the scope {scope:?} must be one or more letters, digits or -_./,"
            ));
        }
    }
    let summary = summary
        .strip_prefix(' ')
        .ok_or_else(|| "one space must follow the colon".to_owned())?;
    if summary.is_empty() || summary.starts_with(char::is_whitespace) {
        return Err("the summary after `: ` is missing".to_owned());
    }
    Ok(())
}

#[cfg(test)]
#[path = "commit_msg_tests.rs"]
mod tests;
