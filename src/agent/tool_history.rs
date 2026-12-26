//! Native replay of recorded tool activity for `convert_history`.
//!
//! `convert_history` used to flatten every `ToolCall`/`ToolResult` transcript
//! record into an Assistant text message (`[ToolCall]: …`, the shape
//! `format_tool_call_summary` produces). That rendering is imitable: on a long
//! session the model reads those lines as its own prior utterances and starts
//! answering with a plain-text `[ToolCall]: …` line instead of a real tool
//! call. Replaying the recorded call/result pairs as native
//! `tool_call`/`tool_result` messages keeps the pattern out of the request.
//!
//! Anything that cannot be replayed faithfully — a result with no recorded
//! call, a call whose result was never recorded (interrupted turn), a legacy
//! session written before `ToolRecord` existed, a `SubagentToolCall` — falls
//! back to the tagged text, byte-identical to the old rendering.

use compact_str::CompactString;
use rig::completion::Message;
use rig::completion::message::{
    AssistantContent, AssistantMessage, CallId, ToolName, ToolResult, ToolResultContent,
};

use crate::session::{MessageRole, SessionMessage, ToolRecord};

/// Provider id synthesized for a replayed call. `ToolRecord::Call.id` is
/// zerostack's own counter, so the prefix keeps it clear of provider-issued
/// ids.
fn synth_call_id(id: u64) -> String {
    format!("zs-call-{id}")
}

/// The tagged-text rendering of a tool transcript record: today's fallback
/// whenever a run cannot be replayed natively.
pub(crate) fn tagged_tool_message(role: MessageRole, content: &str) -> Message {
    let tag = match role {
        MessageRole::ToolResult => "[ToolResult]",
        MessageRole::SubagentToolCall => "[SubagentToolCall]",
        _ => "[ToolCall]",
    };
    Message::assistant(format!("{tag}: {content}"))
}

/// One run of consecutive `ToolCall`/`ToolResult` records, accumulated so a
/// batch of parallel calls becomes a single assistant turn with several
/// tool-call blocks followed by a single user turn carrying every result.
#[derive(Default)]
pub(crate) struct ToolRun {
    records: Vec<RecordedTool>,
}

struct RecordedTool {
    role: MessageRole,
    content: CompactString,
    record: Option<ToolRecord>,
}

impl ToolRun {
    /// Record one `ToolCall`/`ToolResult`/`SubagentToolCall` transcript message.
    pub(crate) fn push(&mut self, msg: &SessionMessage) {
        self.records.push(RecordedTool {
            role: msg.role,
            content: msg.content.clone(),
            record: msg.tool.clone(),
        });
    }

    /// The messages for the accumulated run: native tool call/result pairs when
    /// the run is complete and well-formed, the tagged text otherwise. Always
    /// empties the run.
    pub(crate) fn flush(&mut self) -> Vec<Message> {
        let records = std::mem::take(&mut self.records);
        if records.is_empty() {
            return Vec::new();
        }
        native_replay(&records).unwrap_or_else(|| {
            records
                .iter()
                .map(|r| tagged_tool_message(r.role, &r.content))
                .collect()
        })
    }
}

/// `Some(messages)` when every record in the run is a recorded call answered by
/// a recorded result; `None` when the run has to stay tagged text.
fn native_replay(records: &[RecordedTool]) -> Option<Vec<Message>> {
    let mut calls: Vec<(u64, ToolName, serde_json::Value)> = Vec::new();
    let mut results: Vec<(u64, ToolName, CompactString)> = Vec::new();

    for record in records {
        match (record.role, record.record.as_ref()) {
            (MessageRole::ToolCall, Some(ToolRecord::Call { id, name, args })) => {
                let name = ToolName::new(name.as_str()).ok()?;
                calls.push((*id, name, args.clone()));
            }
            (MessageRole::ToolResult, Some(ToolRecord::Result { call_id, name, .. })) => {
                let name = ToolName::new(name.as_str()).ok()?;
                results.push((*call_id, name, record.content.clone()));
            }
            // A subagent call, a record written before `ToolRecord` existed,
            // or a record whose structured half is missing: not replayable.
            _ => return None,
        }
    }

    // Every call must be answered and every result must answer a call of this
    // same run, or the provider rejects the request (an unmatched `tool_use`).
    if calls.len() != results.len() {
        return None;
    }
    for (call_id, ..) in &calls {
        if !results.iter().any(|(id, ..)| id == call_id) {
            return None;
        }
    }
    for (call_id, ..) in &results {
        if !calls.iter().any(|(id, ..)| id == call_id) {
            return None;
        }
    }

    let blocks = calls
        .iter()
        .map(|(id, name, args)| {
            AssistantContent::tool_call(synth_call_id(*id), name.clone(), args.clone())
        })
        .collect();
    let answered: Vec<ToolResult> = results
        .into_iter()
        .map(|(call_id, name, content)| ToolResult {
            call: CallId::from_wire(synth_call_id(call_id)),
            name,
            content: vec![ToolResultContent::text(content)],
            is_error: false,
        })
        .collect();

    Some(vec![
        Message::Assistant(AssistantMessage::new(blocks)),
        Message::tool_results(answered),
    ])
}
