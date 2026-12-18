use std::{sync::atomic::Ordering, time::Duration};

use anyhow::{Result, ensure};
use rust_i18n::t;

use super::{
    Cancellation, Snapshot,
    provider::{Failure, Provider, Thinking},
};
use crate::git::{Backend, StagedCommitContext};

const PROMPT: &str = include_str!("prompts/commit_message.txt");

pub(crate) struct GeneratedCommitMessage {
    pub(crate) message: String,
    pub(crate) staged_changed: bool,
}

impl Snapshot {
    pub(crate) async fn commit_message(&self, git: Backend) -> Result<GeneratedCommitMessage> {
        let snapshot = self.clone();
        let cancellation = Cancellation::default();
        let cancelled = cancellation.flag();
        blocking::unblock(move || {
            let live = || !cancelled.load(Ordering::Relaxed) && snapshot.is_current();
            let baseline = git.commit_state()?;
            let context = git
                .staged_commit_context(baseline.clone())?
                .ok_or_else(|| anyhow::anyhow!(t!("ai.no_commit_context")))?;
            let context = prompt_context(context)?;
            ensure!(live(), t!("ai.request_changed"));
            let provider = Provider::open(&snapshot.settings, &snapshot.service.credential_scope)
                .map_err(|failure| anyhow::anyhow!(failure.localized()))?;
            ensure!(live(), t!("ai.request_changed"));
            let message = provider
                .complete(
                    PROMPT,
                    &context,
                    1024,
                    Duration::from_secs(30),
                    64 * 1024,
                    Thinking::Default,
                )
                .and_then(|message| validate_message(&message))
                .map_err(|failure| anyhow::anyhow!(failure.localized()))?;
            ensure!(live(), t!("ai.request_changed"));
            let staged_changed = git
                .commit_state()
                .ok()
                .is_some_and(|current| current != baseline);
            Ok(GeneratedCommitMessage {
                message,
                staged_changed,
            })
        })
        .await
    }
}

fn prompt_context(context: StagedCommitContext) -> Result<String> {
    use std::fmt::Write as _;
    let mut summary = String::from("Staged file changes (status, path, rename destination)\n");
    for file in context.files {
        writeln!(summary, "{}", serde_json::to_string(&file)?)?;
    }
    write!(
        summary,
        "\nOmitted file entries: {}. Patch truncated: {}.\n\nStaged patch\n{}",
        context.omitted, context.truncated, context.patch,
    )?;
    Ok(summary)
}

fn unwrap_outer_code_fence(text: &str) -> &str {
    let Some((opening, rest)) = text.split_once('\n') else {
        return text;
    };
    let opening = opening.trim_end();
    let fence_len = opening.bytes().take_while(|&b| b == b'`').count();
    if fence_len < 3 || opening[fence_len..].contains('`') {
        return text;
    }
    let (body, closing) = match rest.rsplit_once('\n') {
        Some((body, closing)) => (body, closing),
        None => ("", rest),
    };
    let closing = closing.trim();
    if closing.len() < fence_len || !closing.bytes().all(|b| b == b'`') {
        return text;
    }
    if body.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.len() >= fence_len && trimmed.bytes().all(|b| b == b'`')
    }) {
        return text;
    }
    body.trim()
}

fn validate_message(raw: &str) -> Result<String, Failure> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let message = unwrap_outer_code_fence(normalized.trim());
    if message.is_empty()
        || message.len() > 8_000
        || message
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(Failure::ResponseShape);
    }
    Ok(message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_plain_commit_message_and_repairs_single_outer_fence() {
        assert_eq!(
            validate_message("  fix(git): preserve the index\r\n\r\nKeep the staged version.\n")
                .unwrap(),
            "fix(git): preserve the index\n\nKeep the staged version."
        );
        assert_eq!(
            validate_message("```\nfix: use the current index\n```").unwrap(),
            "fix: use the current index"
        );
        assert_eq!(
            validate_message("```text\nfix: a\n\nBody.\n```").unwrap(),
            "fix: a\n\nBody."
        );
        let with_body_fence = "fix: handle edge case\n\nExample:\n```rust\nlet x = 1;\n```";
        assert_eq!(validate_message(with_body_fence).unwrap(), with_body_fence);
        let two_fences = "```\nfirst\n```\n\n```\nsecond\n```";
        assert_eq!(validate_message(two_fences).unwrap(), two_fences);
        for malformed in ["", "```\n\n```", "\0fix(git): fix this"] {
            assert_eq!(validate_message(malformed), Err(Failure::ResponseShape));
        }
    }
}
