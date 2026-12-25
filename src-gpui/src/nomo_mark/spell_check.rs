//! 仅对已挂载可见窗口的 Markdown 非代码正文做防抖异步拼写检查；切窗、关闭或禁用即刻取消释放。
use super::*;
use std::collections::HashSet;
use std::ops::Range;
use std::time::Duration;

#[derive(Clone)]
pub(super) struct SpellIssue {
    pub local_range: Range<usize>,
    pub word: String,
}

#[derive(Clone, PartialEq, Eq)]
struct SpellSignature {
    identity: WindowIdentity,
    language: String,
    ignore_camel_case: bool,
    ignore_uppercase: bool,
    dictionary_version: u64,
}

#[derive(Default)]
pub(super) struct ViewSpellState {
    signature: Option<SpellSignature>,
    pub issues: Vec<SpellIssue>,
    serial: u64,
    task: Option<gpui::Task<()>>,
}

impl NomoMark {
    pub(super) fn spell_issue_at(&self, local_byte: usize) -> Option<(Range<usize>, String)> {
        let state = self.spell_state.as_deref()?;
        if state
            .signature
            .as_ref()
            .is_none_or(|sig| sig.identity != self.host.parsed.identity)
        {
            return None;
        }
        state
            .issues
            .iter()
            .find(|issue| issue.local_range.start <= local_byte && local_byte <= issue.local_range.end)
            .map(|issue| (issue.local_range.clone(), issue.word.clone()))
    }

    pub(super) fn sync_spell_check(&mut self, cx: &mut Context<Self>) {
        if self.auxiliary_input {
            return;
        }
        let settings = cx.global::<crate::settings::Settings>();
        if !settings.spell_check_enabled || self.host.pending_count() != 0 {
            if self.spell_marks.is_some() || self.spell_state.is_some() {
                self.spell_marks = None;
                self.spell_state = None;
                cx.notify();
            }
            return;
        }
        let identity = self.host.parsed.identity.clone();
        let language = settings.spell_check_language.clone();
        let ignore_camel_case = settings.spell_check_ignore_camel_case;
        let ignore_uppercase = settings.spell_check_ignore_uppercase;
        let dictionary_version = crate::spell_check::dictionary_version();
        let sig = SpellSignature {
            identity: identity.clone(),
            language: language.clone(),
            ignore_camel_case,
            ignore_uppercase,
            dictionary_version,
        };
        let state = self
            .spell_state
            .get_or_insert_with(|| Box::new(ViewSpellState::default()));
        if state.signature.as_ref() == Some(&sig) {
            return;
        }
        let immediate = state.signature.as_ref().is_none_or(|old| {
            old.dictionary_version != dictionary_version
                || old.language != language
                || old.ignore_camel_case != ignore_camel_case
                || old.ignore_uppercase != ignore_uppercase
                || old.identity.document_id != identity.document_id
        });
        state.serial = state.serial.wrapping_add(1);
        let serial = state.serial;
        state.signature = Some(sig);
        state.task = None;

        let candidates = crate::spell_check::extract_words(
            &self.host.parsed,
            ignore_camel_case,
            ignore_uppercase,
        );
        if candidates.is_empty() {
            state.issues.clear();
            if self.spell_marks.take().is_some() {
                cx.notify();
            }
            return;
        }
        let mut seen = HashSet::with_capacity(candidates.len());
        let mut unique = Vec::new();
        for (_, word) in &candidates {
            if seen.insert(word.clone()) {
                unique.push(word.clone());
            }
        }
        let base = identity.from_byte;
        let revision = identity.revision;
        state.task = Some(cx.spawn(async move |this, cx| {
            if !immediate {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
            }
            let misspelled = cx
                .background_executor()
                .spawn(async move { crate::spell_check::check_words(&unique, &language) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !cx.global::<crate::settings::Settings>().spell_check_enabled {
                    view.spell_marks = None;
                    view.spell_state = None;
                    cx.notify();
                    return;
                }
                let Some(state) = view.spell_state.as_deref_mut() else {
                    return;
                };
                if state.serial != serial || view.host.parsed.identity != identity {
                    return;
                }
                state.issues.clear();
                let mut ranges: Vec<Range<u64>> = Vec::new();
                for (local_range, word) in candidates {
                    if misspelled.contains(&word) {
                        let global = base + local_range.start as u64..base + local_range.end as u64;
                        if let Some(last) = ranges.last_mut()
                            && last.end >= global.start
                        {
                            last.end = last.end.max(global.end);
                        } else {
                            ranges.push(global);
                        }
                        state.issues.push(SpellIssue { local_range, word });
                    }
                }
                view.spell_marks = (!ranges.is_empty()).then(|| DiagnosticMarks {
                    identity,
                    revision,
                    kind: DiagnosticKind::Spell,
                    ranges,
                });
                cx.notify();
            });
        }));
    }
}
