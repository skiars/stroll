use std::fmt::Write as _;

use anyhow::{Result, anyhow};
use gpui_component::input::Rope;
use lsp_types::{DiagnosticSeverity, LocationLink, Range};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, DeserializeOwned, MapAccess, Visitor},
    ser::SerializeMap,
};
use serde_json::{Value, json};

use super::{Document, Event, LspRpcError, Query, lsp_position};

pub(crate) const RPC_NEEDS_RECONNECT: i64 = -32900;
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
#[allow(dead_code)]
pub(crate) const CONTENT_MODIFIED: i64 = -32801;
#[allow(dead_code)]
pub(crate) const FILE_PROGRESS_PROCESSING: u32 = 1;
pub(crate) const FILE_PROGRESS_FATAL_ERROR: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RpcRef(pub Value);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LeanFileProgressTextDocument {
    pub uri: String,
    #[serde(default)]
    pub version: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileProgressProcessingInfo {
    pub range: Range,
    #[serde(default)]
    pub kind: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LeanFileProgressParams {
    pub text_document: LeanFileProgressTextDocument,
    #[serde(default)]
    pub processing: Vec<FileProgressProcessingInfo>,
}

pub(crate) fn format_progress_summary(processing: &[FileProgressProcessingInfo]) -> Option<String> {
    let active = || {
        processing
            .iter()
            .filter(|info| info.kind != Some(FILE_PROGRESS_FATAL_ERROR))
    };
    let start_line = active().map(|info| info.range.start.line).min()?;
    let end_line = active().map(|info| info.range.end.line).max()?;
    let start = start_line + 1;
    let end = end_line.max(start_line) + 1;
    Some(if start == end {
        format!("Elaborating L{start}")
    } else {
        format!("Elaborating L{start}\u{2013}L{end}")
    })
}

pub(crate) fn has_fatal_progress(processing: &[FileProgressProcessingInfo]) -> bool {
    processing
        .iter()
        .any(|info| info.kind == Some(FILE_PROGRESS_FATAL_ERROR))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlainGoal {
    #[serde(default)]
    pub rendered: String,
    #[serde(default)]
    pub goals: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlainTermGoal {
    pub goal: String,
    pub range: Range,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TaggedText<T> {
    Text(String),
    Append(Vec<TaggedText<T>>),
    Tag(T, Box<TaggedText<T>>),
}

impl<T: Serialize> Serialize for TaggedText<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::Text(text) => map.serialize_entry("text", text)?,
            Self::Append(items) => map.serialize_entry("append", items)?,
            Self::Tag(tag, inner) => map.serialize_entry("tag", &(tag, inner))?,
        }
        map.end()
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for TaggedText<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct TaggedTextVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for TaggedTextVisitor<T> {
            type Value = TaggedText<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a TaggedText object with 'text', 'append', or 'tag'")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut result = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "text" if result.is_none() => {
                            result = Some(TaggedText::Text(map.next_value()?));
                        }
                        "append" if result.is_none() => {
                            result = Some(TaggedText::Append(map.next_value()?));
                        }
                        "tag" if result.is_none() => {
                            let (tag, inner): (T, Box<TaggedText<T>>) = map.next_value()?;
                            result = Some(TaggedText::Tag(tag, inner));
                        }
                        "text" | "append" | "tag" => {
                            return Err(de::Error::custom("duplicate TaggedText variant key"));
                        }
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }
                result.ok_or_else(|| de::Error::custom("missing TaggedText key"))
            }
        }

        deserializer.deserialize_map(TaggedTextVisitor(std::marker::PhantomData))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubexprInfo {
    pub info: RpcRef,
    #[serde(default)]
    pub subexpr_pos: String,
    #[serde(default)]
    pub diff_status: Option<String>,
}

pub(crate) type CodeWithInfos = TaggedText<SubexprInfo>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InteractiveHypothesisBundle {
    pub names: Vec<String>,
    #[serde(default)]
    pub fvar_ids: Vec<String>,
    #[serde(rename = "type")]
    pub type_: CodeWithInfos,
    #[serde(default)]
    pub val: Option<CodeWithInfos>,
    #[serde(default)]
    pub is_instance: Option<bool>,
    #[serde(default)]
    pub is_type: Option<bool>,
    #[serde(default)]
    pub is_inserted: Option<bool>,
    #[serde(default)]
    pub is_removed: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InteractiveGoal {
    pub hyps: Vec<InteractiveHypothesisBundle>,
    #[serde(rename = "type")]
    pub type_: CodeWithInfos,
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub goal_prefix: Option<String>,
    #[serde(default)]
    pub mvar_id: Option<String>,
    #[serde(default)]
    pub ctx: Option<RpcRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InteractiveGoals {
    pub goals: Vec<InteractiveGoal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InteractiveTermGoal {
    pub hyps: Vec<InteractiveHypothesisBundle>,
    #[serde(rename = "type")]
    pub type_: CodeWithInfos,
    pub range: Range,
    #[serde(default)]
    pub term: Option<RpcRef>,
    #[serde(default)]
    pub ctx: Option<RpcRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StrictOrLazy {
    Strict(Vec<MessageData>),
    Lazy(RpcRef),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MsgEmbed {
    Expr(CodeWithInfos),
    Goal(InteractiveGoal),
    Trace {
        indent: u32,
        cls: String,
        msg: Box<MessageData>,
        collapsed: bool,
        children: StrictOrLazy,
    },
    Widget {
        alt: Option<Box<MessageData>>,
    },
    Unknown(Value),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TracePayload {
    indent: u32,
    cls: String,
    msg: Box<MessageData>,
    collapsed: bool,
    children: StrictOrLazy,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WidgetPayload {
    #[serde(default)]
    alt: Option<Box<MessageData>>,
}

impl Serialize for MsgEmbed {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Expr(code) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("expr", code)?;
                map.end()
            }
            Self::Goal(goal) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("goal", goal)?;
                map.end()
            }
            Self::Trace {
                indent,
                cls,
                msg,
                collapsed,
                children,
            } => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(
                    "trace",
                    &TracePayload {
                        indent: *indent,
                        cls: cls.clone(),
                        msg: msg.clone(),
                        collapsed: *collapsed,
                        children: children.clone(),
                    },
                )?;
                map.end()
            }
            Self::Widget { alt } => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("widget", &WidgetPayload { alt: alt.clone() })?;
                map.end()
            }
            Self::Unknown(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for MsgEmbed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let Some(object) = value.as_object() else {
            return Ok(Self::Unknown(value));
        };
        if let Some(expr) = object.get("expr") {
            let code = serde_json::from_value(expr.clone()).map_err(de::Error::custom)?;
            return Ok(Self::Expr(code));
        }
        if let Some(goal) = object.get("goal") {
            let goal = serde_json::from_value(goal.clone()).map_err(de::Error::custom)?;
            return Ok(Self::Goal(goal));
        }
        if let Some(trace) = object.get("trace") {
            let payload: TracePayload =
                serde_json::from_value(trace.clone()).map_err(de::Error::custom)?;
            return Ok(Self::Trace {
                indent: payload.indent,
                cls: payload.cls,
                msg: payload.msg,
                collapsed: payload.collapsed,
                children: payload.children,
            });
        }
        if let Some(widget) = object.get("widget") {
            if let Ok(payload) = serde_json::from_value::<WidgetPayload>(widget.clone()) {
                return Ok(Self::Widget { alt: payload.alt });
            }
            return Ok(Self::Widget { alt: None });
        }
        Ok(Self::Unknown(value))
    }
}

pub(crate) type MessageData = TaggedText<MsgEmbed>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InteractiveDiagnostic {
    pub range: Range,
    #[serde(default)]
    pub full_range: Option<Range>,
    #[serde(default)]
    pub severity: Option<DiagnosticSeverity>,
    pub message: MessageData,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InfoPopup {
    #[serde(rename = "type", default)]
    pub type_: Option<CodeWithInfos>,
    #[serde(default)]
    pub expr_explicit: Option<CodeWithInfos>,
    #[serde(default)]
    pub doc: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GoToKind {
    Declaration,
    Definition,
    Type,
}

pub(crate) trait TagPlainText {
    fn write_plain_text(&self, inner: &str, out: &mut String);
}

impl TagPlainText for SubexprInfo {
    fn write_plain_text(&self, inner: &str, out: &mut String) {
        out.push_str(inner);
    }
}

impl TagPlainText for MsgEmbed {
    fn write_plain_text(&self, inner: &str, out: &mut String) {
        if !inner.is_empty() {
            out.push_str(inner);
            return;
        }
        match self {
            Self::Expr(code) => code.write_plain_text(out),
            Self::Goal(goal) => out.push_str(&goal.plain_text()),
            Self::Trace {
                indent,
                cls,
                msg,
                children,
                ..
            } => {
                for _ in 0..*indent {
                    out.push_str("  ");
                }
                _ = write!(out, "[{cls}] ");
                msg.write_plain_text(out);
                if let StrictOrLazy::Strict(items) = children {
                    for child in items {
                        out.push('\n');
                        child.write_plain_text(out);
                    }
                }
            }
            Self::Widget { alt: Some(alt) } => alt.write_plain_text(out),
            Self::Widget { alt: None } | Self::Unknown(_) => {}
        }
    }
}

impl<T: TagPlainText> TaggedText<T> {
    pub(crate) fn write_plain_text(&self, out: &mut String) {
        match self {
            Self::Text(text) => out.push_str(text),
            Self::Append(items) => {
                for item in items {
                    item.write_plain_text(out);
                }
            }
            Self::Tag(tag, inner) => {
                let mut nested = String::new();
                inner.write_plain_text(&mut nested);
                tag.write_plain_text(&nested, out);
            }
        }
    }

    pub(crate) fn plain_text(&self) -> String {
        let mut out = String::new();
        self.write_plain_text(&mut out);
        out
    }
}

impl InteractiveHypothesisBundle {
    pub(crate) fn plain_text(&self) -> String {
        let mut out = String::new();
        if !self.names.is_empty() {
            out.push_str(&self.names.join(" "));
            out.push_str(" : ");
        }
        self.type_.write_plain_text(&mut out);
        if let Some(val) = &self.val {
            out.push_str(" := ");
            val.write_plain_text(&mut out);
        }
        out
    }
}

impl InteractiveGoal {
    pub(crate) fn plain_text(&self) -> String {
        let mut out = String::new();
        if let Some(name) = &self.user_name
            && !name.is_empty()
        {
            _ = writeln!(out, "case {name}");
        }
        for hyp in &self.hyps {
            _ = writeln!(out, "{}", hyp.plain_text());
        }
        out.push_str(self.goal_prefix.as_deref().unwrap_or("\u{22a2} "));
        self.type_.write_plain_text(&mut out);
        out
    }
}

impl InteractiveTermGoal {
    pub(crate) fn plain_text(&self) -> String {
        let mut out = String::new();
        for hyp in &self.hyps {
            _ = writeln!(out, "{}", hyp.plain_text());
        }
        out.push_str("\u{22a2} ");
        self.type_.write_plain_text(&mut out);
        out
    }
}

pub(crate) trait CollectRpcRefs {
    fn collect_into(&self, refs: &mut Vec<RpcRef>);
}

impl<T: CollectRpcRefs> CollectRpcRefs for [T] {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        for item in self {
            item.collect_into(refs);
        }
    }
}

impl<T: CollectRpcRefs> CollectRpcRefs for Option<T> {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        if let Some(item) = self {
            item.collect_into(refs);
        }
    }
}

impl CollectRpcRefs for CodeWithInfos {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        match self {
            Self::Text(_) => {}
            Self::Append(items) => items.as_slice().collect_into(refs),
            Self::Tag(subexpr, inner) => {
                refs.push(subexpr.info.clone());
                inner.collect_into(refs);
            }
        }
    }
}

impl CollectRpcRefs for InteractiveHypothesisBundle {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        self.type_.collect_into(refs);
        self.val.collect_into(refs);
    }
}

impl CollectRpcRefs for InteractiveGoal {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        self.hyps.as_slice().collect_into(refs);
        self.type_.collect_into(refs);
        if let Some(ctx) = &self.ctx {
            refs.push(ctx.clone());
        }
    }
}

impl CollectRpcRefs for InteractiveTermGoal {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        self.hyps.as_slice().collect_into(refs);
        self.type_.collect_into(refs);
        if let Some(term) = &self.term {
            refs.push(term.clone());
        }
        if let Some(ctx) = &self.ctx {
            refs.push(ctx.clone());
        }
    }
}

impl CollectRpcRefs for MessageData {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        match self {
            Self::Text(_) => {}
            Self::Append(items) => items.as_slice().collect_into(refs),
            Self::Tag(embed, inner) => {
                match embed {
                    MsgEmbed::Expr(code) => code.collect_into(refs),
                    MsgEmbed::Goal(goal) => goal.collect_into(refs),
                    MsgEmbed::Trace { msg, children, .. } => {
                        msg.collect_into(refs);
                        match children {
                            StrictOrLazy::Strict(items) => items.as_slice().collect_into(refs),
                            StrictOrLazy::Lazy(rpc_ref) => refs.push(rpc_ref.clone()),
                        }
                    }
                    MsgEmbed::Widget { alt } => {
                        if let Some(alt) = alt {
                            alt.collect_into(refs);
                        }
                    }
                    MsgEmbed::Unknown(_) => {}
                }
                inner.collect_into(refs);
            }
        }
    }
}

impl CollectRpcRefs for InteractiveDiagnostic {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        self.message.collect_into(refs);
    }
}

impl CollectRpcRefs for InfoPopup {
    fn collect_into(&self, refs: &mut Vec<RpcRef>) {
        self.type_.collect_into(refs);
        self.expr_explicit.collect_into(refs);
    }
}

pub(crate) fn collect_rpc_refs<T: CollectRpcRefs + ?Sized>(value: &T) -> Vec<RpcRef> {
    let mut refs = Vec::new();
    value.collect_into(&mut refs);
    refs
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LeanInfoSnapshot {
    pub goals: Option<Vec<InteractiveGoal>>,
    pub term_goal: Option<InteractiveTermGoal>,
    pub diagnostics: Vec<InteractiveDiagnostic>,
    pub plain_goal_fallback: Option<PlainGoal>,
    pub plain_term_goal_fallback: Option<PlainTermGoal>,
    pub is_rpc: bool,
    pub rpc_session_id: Option<String>,
    pub refs: Vec<RpcRef>,
}

impl LeanInfoSnapshot {
    pub(crate) fn release(&mut self, document: &Document) {
        let refs = std::mem::take(&mut self.refs);
        if let Some(session_id) = &self.rpc_session_id
            && !refs.is_empty()
        {
            document.lean_rpc_release(session_id, refs);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcConnectResult {
    session_id: String,
}

impl Document {
    pub(crate) async fn lean_rpc_connect(&self, text: Rope) -> Result<String> {
        let response = self.request(Query::LeanRpcConnect, text).await?;
        let result: RpcConnectResult = serde_json::from_value(response.value)?;
        Ok(result.session_id)
    }

    pub(crate) fn lean_rpc_keep_alive(&self, session_id: &str) {
        _ = self.client.0.events.send(Event::LeanRpcKeepAlive {
            document: self.key.clone(),
            session_id: session_id.to_owned(),
        });
    }

    pub(crate) fn lean_rpc_release(&self, session_id: &str, refs: Vec<RpcRef>) {
        if refs.is_empty() {
            return;
        }
        _ = self.client.0.events.send(Event::LeanRpcRelease {
            document: self.key.clone(),
            session_id: session_id.to_owned(),
            refs,
        });
    }

    pub(crate) async fn lean_rpc_call<P: Serialize, R: DeserializeOwned>(
        &self,
        session_id: &str,
        text: Rope,
        offset: usize,
        method: &str,
        params: P,
    ) -> Result<R> {
        let position = lsp_position(&text, offset);
        let params = serde_json::to_value(params)?;
        let response = self
            .request(
                Query::LeanRpcCall {
                    session_id: session_id.to_owned(),
                    position,
                    method: method.to_owned(),
                    params,
                },
                text,
            )
            .await?;
        Ok(serde_json::from_value(response.value)?)
    }

    pub(crate) async fn lean_plain_goal(
        &self,
        text: Rope,
        offset: usize,
    ) -> Result<Option<PlainGoal>> {
        let position = lsp_position(&text, offset);
        let response = self.request(Query::LeanPlainGoal(position), text).await?;
        Ok(serde_json::from_value(response.value)?)
    }

    pub(crate) async fn lean_plain_term_goal(
        &self,
        text: Rope,
        offset: usize,
    ) -> Result<Option<PlainTermGoal>> {
        let position = lsp_position(&text, offset);
        let response = self
            .request(Query::LeanPlainTermGoal(position), text)
            .await?;
        Ok(serde_json::from_value(response.value)?)
    }
}

fn rpc_error_code(error: &anyhow::Error) -> Option<i64> {
    error.downcast_ref::<LspRpcError>().map(|err| err.code)
}

fn is_rpc_needs_reconnect(error: &anyhow::Error) -> bool {
    rpc_error_code(error) == Some(RPC_NEEDS_RECONNECT)
}

fn is_method_not_found(error: &anyhow::Error) -> bool {
    rpc_error_code(error) == Some(METHOD_NOT_FOUND)
}

async fn rpc_call_with_reconnect<P: Serialize + Clone, R: DeserializeOwned>(
    document: &Document,
    session_id: &mut Option<String>,
    text: &Rope,
    offset: usize,
    method: &str,
    params: P,
) -> Result<R> {
    if session_id.is_none() {
        *session_id = Some(document.lean_rpc_connect(text.clone()).await?);
    }
    let current = session_id.as_deref().expect("session id initialized");
    match document
        .lean_rpc_call(current, text.clone(), offset, method, params.clone())
        .await
    {
        Ok(result) => Ok(result),
        Err(error) if is_rpc_needs_reconnect(&error) => {
            let fresh = document.lean_rpc_connect(text.clone()).await?;
            *session_id = Some(fresh.clone());
            document
                .lean_rpc_call(&fresh, text.clone(), offset, method, params)
                .await
        }
        Err(error) => Err(error),
    }
}

async fn fetch_plain_fallback(
    document: &Document,
    text: &Rope,
    offset: usize,
) -> Result<LeanInfoSnapshot> {
    let plain_goal_fallback = match document.lean_plain_goal(text.clone(), offset).await {
        Ok(goal) => goal,
        Err(error) if is_method_not_found(&error) => None,
        Err(error) => return Err(error),
    };
    let plain_term_goal_fallback = match document.lean_plain_term_goal(text.clone(), offset).await {
        Ok(goal) => goal,
        Err(error) if is_method_not_found(&error) => None,
        Err(error) => return Err(error),
    };
    Ok(LeanInfoSnapshot {
        plain_goal_fallback,
        plain_term_goal_fallback,
        is_rpc: false,
        ..Default::default()
    })
}

pub(crate) async fn fetch_infoview_snapshot(
    document: &Document,
    session_id: &mut Option<String>,
    text: Rope,
    offset: usize,
) -> Result<LeanInfoSnapshot> {
    let position = lsp_position(&text, offset);
    let goal_params = json!({
        "textDocument": { "uri": document.uri() },
        "position": position,
    });

    if session_id.is_none() {
        match document.lean_rpc_connect(text.clone()).await {
            Ok(id) => *session_id = Some(id),
            Err(error) if is_method_not_found(&error) => {
                return fetch_plain_fallback(document, &text, offset).await;
            }
            Err(error) => return Err(error),
        }
    }

    let goals_res: Option<InteractiveGoals> = match rpc_call_with_reconnect(
        document,
        session_id,
        &text,
        offset,
        "Lean.Widget.getInteractiveGoals",
        goal_params.clone(),
    )
    .await
    {
        Ok(goals) => goals,
        Err(error) if is_method_not_found(&error) => {
            *session_id = None;
            return fetch_plain_fallback(document, &text, offset).await;
        }
        Err(error) => return Err(error),
    };
    let goals_sid = session_id.clone();

    let term_goal: Option<InteractiveTermGoal> = match rpc_call_with_reconnect(
        document,
        session_id,
        &text,
        offset,
        "Lean.Widget.getInteractiveTermGoal",
        goal_params.clone(),
    )
    .await
    {
        Ok(term_goal) => term_goal,
        Err(error) if is_method_not_found(&error) => None,
        Err(error) => return Err(error),
    };

    let diagnostics: Vec<InteractiveDiagnostic> = match rpc_call_with_reconnect(
        document,
        session_id,
        &text,
        offset,
        "Lean.Widget.getInteractiveDiagnostics",
        json!({}),
    )
    .await
    {
        Ok(diagnostics) => diagnostics,
        Err(error) if is_method_not_found(&error) => Vec::new(),
        Err(error) => return Err(error),
    };

    // If a reconnect occurred mid-fetch, re-run goals/term_goal under the active session
    // so every collected RpcRef belongs to the returned session_id.
    let (goals, term_goal, diagnostics) = if *session_id != goals_sid {
        let goals_res: Option<InteractiveGoals> = rpc_call_with_reconnect(
            document,
            session_id,
            &text,
            offset,
            "Lean.Widget.getInteractiveGoals",
            goal_params.clone(),
        )
        .await?;
        let term_goal: Option<InteractiveTermGoal> = match rpc_call_with_reconnect(
            document,
            session_id,
            &text,
            offset,
            "Lean.Widget.getInteractiveTermGoal",
            goal_params,
        )
        .await
        {
            Ok(term_goal) => term_goal,
            Err(error) if is_method_not_found(&error) => None,
            Err(error) => return Err(error),
        };
        let diagnostics: Vec<InteractiveDiagnostic> = match rpc_call_with_reconnect(
            document,
            session_id,
            &text,
            offset,
            "Lean.Widget.getInteractiveDiagnostics",
            json!({}),
        )
        .await
        {
            Ok(diagnostics) => diagnostics,
            Err(error) if is_method_not_found(&error) => Vec::new(),
            Err(error) => return Err(error),
        };
        (goals_res.map(|g| g.goals), term_goal, diagnostics)
    } else {
        (goals_res.map(|g| g.goals), term_goal, diagnostics)
    };

    let mut refs = Vec::new();
    if let Some(goals) = &goals {
        goals.as_slice().collect_into(&mut refs);
    }
    term_goal.collect_into(&mut refs);
    diagnostics.as_slice().collect_into(&mut refs);

    Ok(LeanInfoSnapshot {
        goals,
        term_goal,
        diagnostics,
        plain_goal_fallback: None,
        plain_term_goal_fallback: None,
        is_rpc: true,
        rpc_session_id: session_id.clone(),
        refs,
    })
}

pub(crate) async fn info_to_interactive(
    document: &Document,
    session_id: &mut Option<String>,
    text: Rope,
    offset: usize,
    info: RpcRef,
) -> Result<InfoPopup> {
    rpc_call_with_reconnect(
        document,
        session_id,
        &text,
        offset,
        "Lean.Widget.InteractiveDiagnostics.infoToInteractive",
        info,
    )
    .await
    .map_err(|error| {
        if is_rpc_needs_reconnect(&error) {
            anyhow!("Lean RPC session expired while inspecting expression info")
        } else {
            error
        }
    })
}

pub(crate) async fn goto_location(
    document: &Document,
    session_id: &mut Option<String>,
    text: Rope,
    offset: usize,
    kind: GoToKind,
    info: RpcRef,
) -> Result<Vec<LocationLink>> {
    rpc_call_with_reconnect(
        document,
        session_id,
        &text,
        offset,
        "Lean.Widget.getGoToLocation",
        json!({ "kind": kind, "info": info }),
    )
    .await
    .map_err(|error| {
        if is_rpc_needs_reconnect(&error) {
            anyhow!("Lean RPC session expired while resolving go-to location")
        } else {
            error
        }
    })
}

pub(crate) async fn lazy_trace_children(
    document: &Document,
    session_id: &mut Option<String>,
    text: Rope,
    offset: usize,
    children: RpcRef,
) -> Result<Vec<MessageData>> {
    rpc_call_with_reconnect(
        document,
        session_id,
        &text,
        offset,
        "Lean.Widget.lazyTraceChildrenToInteractive",
        children,
    )
    .await
    .map_err(|error| {
        if is_rpc_needs_reconnect(&error) {
            anyhow!("Lean RPC session expired while loading trace children")
        } else {
            error
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::{Client, ServerProgress};
    use futures_lite::future::{block_on, race};
    use lsp_types::Position;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn deserializes_interactive_types_and_collects_refs() -> Result<()> {
        let code_json = json!({
            "append": [
                {"text": "Nat"},
                {"tag": [
                    {"info": {"p": 1}, "subexprPos": "/0", "diffStatus": "wasChanged"},
                    {"text": ".succ"}
                ]}
            ]
        });
        let code: CodeWithInfos = serde_json::from_value(code_json.clone())?;
        assert_eq!(code.plain_text(), "Nat.succ");
        assert_eq!(serde_json::to_value(&code)?, code_json);

        let goals_json = json!({
            "goals": [{
                "userName": "succ",
                "goalPrefix": "⊢ ",
                "mvarId": "_uniq.42",
                "ctx": {"p": 2},
                "hyps": [{
                    "names": ["n", "m"],
                    "fvarIds": ["_fvar.1", "_fvar.2"],
                    "type": {"tag": [{"info": {"p": 3}, "subexprPos": ""}, {"text": "Nat"}]},
                    "val": {"text": "0"},
                    "isInstance": false,
                    "isType": true,
                    "isInserted": true,
                    "isRemoved": false
                }],
                "type": {"tag": [{"info": {"p": 4}, "subexprPos": ""}, {"text": "n = m"}]}
            }]
        });
        let goals: InteractiveGoals = serde_json::from_value(goals_json)?;
        assert_eq!(goals.goals.len(), 1);
        let hyp = &goals.goals[0].hyps[0];
        assert_eq!(hyp.is_inserted, Some(true));
        assert_eq!(hyp.is_removed, Some(false));
        assert_eq!(hyp.is_instance, Some(false));
        assert_eq!(hyp.is_type, Some(true));
        assert_eq!(
            goals.goals[0].plain_text(),
            "case succ\nn m : Nat := 0\n⊢ n = m"
        );
        assert_eq!(
            collect_rpc_refs(goals.goals.as_slice()),
            vec![
                RpcRef(json!({"p": 3})),
                RpcRef(json!({"p": 4})),
                RpcRef(json!({"p": 2}))
            ]
        );

        let term_goal_json = json!({
            "hyps": [{
                "names": ["inst"],
                "type": {"text": "Add Nat"},
                "isInstance": true
            }],
            "type": {"tag": [{"info": {"p": 5}, "subexprPos": ""}, {"text": "Nat"}]},
            "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 5}},
            "term": {"p": 6},
            "ctx": {"p": 7}
        });
        let term_goal: InteractiveTermGoal = serde_json::from_value(term_goal_json)?;
        assert_eq!(term_goal.hyps[0].is_instance, Some(true));
        assert_eq!(term_goal.plain_text(), "inst : Add Nat\n⊢ Nat");
        assert_eq!(
            collect_rpc_refs(&term_goal),
            vec![
                RpcRef(json!({"p": 5})),
                RpcRef(json!({"p": 6})),
                RpcRef(json!({"p": 7}))
            ]
        );

        let diag_json = json!({
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 4}},
            "fullRange": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 0}},
            "severity": 1,
            "message": {
                "append": [
                    {"tag": [{"expr": {"tag": [{"info": {"p": 8}}, {"text": "x"}]}}, {"text": ""}]},
                    {"text": " "},
                    {"tag": [{
                        "trace": {
                            "indent": 1,
                            "cls": "Elab.step",
                            "msg": {"text": "elaborating"},
                            "collapsed": true,
                            "children": {"lazy": {"p": 9}}
                        }
                    }, {"text": ""}]},
                    {"tag": [{
                        "trace": {
                            "indent": 0,
                            "cls": "Meta",
                            "msg": {"text": "strict"},
                            "collapsed": false,
                            "children": {"strict": [{"text": "child"}]}
                        }
                    }, {"text": ""}]},
                    {"tag": [{"widget": {"wi": {"id": "custom"}, "alt": {"text": "alt-widget"}}}, {"text": ""}]},
                    {"tag": [{"futureEmbed": {"foo": 1}}, {"text": "kept"}]}
                ]
            }
        });
        let diag: InteractiveDiagnostic = serde_json::from_value(diag_json)?;
        assert_eq!(diag.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(
            collect_rpc_refs(&diag),
            vec![RpcRef(json!({"p": 8})), RpcRef(json!({"p": 9}))]
        );
        assert!(diag.message.plain_text().contains("alt-widget"));
        assert!(diag.message.plain_text().contains("kept"));

        let popup: InfoPopup = serde_json::from_value(json!({
            "type": {"tag": [{"info": {"p": 10}}, {"text": "Nat"}]},
            "exprExplicit": {"tag": [{"info": {"p": 11}}, {"text": "@Nat.zero"}]},
            "doc": "Natural number zero"
        }))?;
        assert_eq!(popup.doc.as_deref(), Some("Natural number zero"));
        assert_eq!(
            collect_rpc_refs(&popup),
            vec![RpcRef(json!({"p": 10})), RpcRef(json!({"p": 11}))]
        );

        assert_eq!(
            format_progress_summary(&[FileProgressProcessingInfo {
                range: Range::new(Position::new(41, 0), Position::new(179, 0)),
                kind: Some(1),
            }]),
            Some("Elaborating L42\u{2013}L180".to_owned())
        );
        Ok(())
    }

    #[test]
    fn mock_lean_lsp_and_rpc_lifecycle() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let log_path = dir.path().join("events.jsonl");
        let file_path = dir.path().join("Main.lean");
        let text = Rope::from("def f : 𝕏 := by\n  sorry\n");
        let restarted_text = Rope::from("def f : 𝕏 := 1\n");

        let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
        command.args([
            "-u",
            "-c",
            r#"
import json, sys

log_path = sys.argv[1]
stream = sys.stdin.buffer
out = sys.stdout.buffer

def send(obj):
    data = json.dumps(obj).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(data) + data)
    out.flush()

def log(entry):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

session_counter = 0
expire_next_call = True

while header := stream.readline():
    length = int(header.split(b":", 1)[1])
    while stream.readline().strip():
        pass
    msg = json.loads(stream.read(length))
    method = msg.get("method")
    if "id" not in msg:
        log({"notification": method, "params": msg.get("params")})
        if method == "textDocument/didOpen":
            uri = msg["params"]["textDocument"]["uri"]
            send({
                "jsonrpc": "2.0",
                "method": "$/lean/fileProgress",
                "params": {
                    "textDocument": {"uri": uri, "version": msg["params"]["textDocument"]["version"]},
                    "processing": [{"range": {"start": {"line": 41, "character": 0}, "end": {"line": 179, "character": 0}}, "kind": 1}]
                }
            })
        elif method == "textDocument/didChange":
            uri = msg["params"]["textDocument"]["uri"]
            send({
                "jsonrpc": "2.0",
                "method": "$/lean/fileProgress",
                "params": {
                    "textDocument": {"uri": uri, "version": msg["params"]["textDocument"]["version"]},
                    "processing": []
                }
            })
        continue

    msg_id = msg["id"]
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"capabilities": {"textDocumentSync": 1}}})
    elif method == "$/lean/rpc/connect":
        session_counter += 1
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"sessionId": f"sess-{session_counter}"}})
    elif method == "$/lean/rpc/call":
        rpc_method = params["method"]
        sid = params["sessionId"]
        log({"rpc": rpc_method, "sessionId": sid, "position": params["position"], "params": params["params"]})
        if expire_next_call and rpc_method == "Lean.Widget.getInteractiveGoals":
            expire_next_call = False
            send({"jsonrpc": "2.0", "id": msg_id, "error": {"code": -32900, "message": "RPC session expired"}})
        elif rpc_method == "Lean.Widget.getInteractiveGoals":
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "goals": [{
                        "hyps": [{
                            "names": ["x"],
                            "type": {"tag": [{"info": {"p": 101}, "subexprPos": ""}, {"text": "𝕏"}]}
                        }],
                        "type": {"tag": [{"info": {"p": 102}, "subexprPos": ""}, {"text": "𝕏"}]},
                        "ctx": {"p": 103}
                    }]
                }
            })
        elif rpc_method == "Lean.Widget.getInteractiveTermGoal":
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "hyps": [],
                    "type": {"text": "𝕏"},
                    "range": {"start": {"line": 0, "character": 8}, "end": {"line": 0, "character": 10}},
                    "term": {"p": 104}
                }
            })
        elif rpc_method == "Lean.Widget.getInteractiveDiagnostics":
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": [{
                    "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 7}},
                    "severity": 2,
                    "message": {"tag": [{"trace": {"indent": 0, "cls": "Elab", "msg": {"text": "sorry"}, "collapsed": True, "children": {"lazy": {"p": 105}}}}, {"text": ""}]}
                }]
            })
        elif rpc_method == "Lean.Widget.InteractiveDiagnostics.infoToInteractive":
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "type": {"tag": [{"info": {"p": 201}}, {"text": "Type"}]},
                    "doc": "Surrogate pair type"
                }
            })
        elif rpc_method == "Lean.Widget.getGoToLocation":
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": [{
                    "targetUri": params["textDocument"]["uri"],
                    "targetRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}},
                    "targetSelectionRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}}
                }]
            })
        elif rpc_method == "Lean.Widget.lazyTraceChildrenToInteractive":
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": [{"text": "declaration uses 'sorry'"}]
            })
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": msg_id, "result": None})
    else:
        send({"jsonrpc": "2.0", "id": msg_id, "error": {"code": -32601, "message": "Method not found"}})
"#,
            log_path.to_str().unwrap(),
        ]);

        let client = Client::start(command, dir.path().to_owned(), Value::Null)?;
        let (document, refresh) =
            client.open_document(&file_path, "lean4", text.clone(), text.clone())?;

        let wait_progress = |expected_non_empty: bool| {
            block_on(race(
                async {
                    loop {
                        refresh.recv().await?;
                        if let Some(items) = document.take_lean_progress() {
                            if items.is_empty() != expected_non_empty {
                                return Ok(items);
                            }
                        }
                    }
                },
                async {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < deadline {
                        futures_lite::future::yield_now().await;
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    anyhow::bail!("timed out waiting for $/lean/fileProgress");
                },
            ))
        };

        // 1. $/lean/fileProgress updates both document.take_lean_progress() and client.progress().
        let items = wait_progress(true)?;
        assert_eq!(items.len(), 1);
        assert_eq!(
            client.progress(),
            Some(ServerProgress {
                title: "Lean".into(),
                message: Some("Elaborating L42\u{2013}L180".into()),
                percentage: None,
            })
        );
        assert!(document.take_lean_progress().is_none());

        // Trigger didChange to clear progress -> verify both clear.
        let edited_text = Rope::from("def f : 𝕏 := by\n  sorry \n");
        document.changed(edited_text.clone());
        let cleared = wait_progress(false)?;
        assert!(cleared.is_empty());
        assert_eq!(client.progress(), None);

        // 2. Connect + -32900 reconnect + UTF-16 surrogate pair position conversion (𝕏 is 2 UTF-16 units).
        let offset_after_x = "def f : 𝕏".len();
        let mut session_id = None;
        let mut snapshot = block_on(fetch_infoview_snapshot(
            &document,
            &mut session_id,
            edited_text.clone(),
            offset_after_x,
        ))?;
        assert!(snapshot.is_rpc);
        assert_eq!(session_id.as_deref(), Some("sess-2"));
        assert_eq!(snapshot.rpc_session_id.as_deref(), Some("sess-2"));
        assert_eq!(snapshot.goals.as_ref().map(Vec::len), Some(1));
        assert!(snapshot.term_goal.is_some());
        assert_eq!(snapshot.diagnostics.len(), 1);
        assert_eq!(
            snapshot.refs,
            vec![
                RpcRef(json!({"p": 101})),
                RpcRef(json!({"p": 102})),
                RpcRef(json!({"p": 103})),
                RpcRef(json!({"p": 104})),
                RpcRef(json!({"p": 105})),
            ]
        );

        // 3. infoToInteractive, getGoToLocation, lazyTraceChildrenToInteractive
        let popup = block_on(info_to_interactive(
            &document,
            &mut session_id,
            edited_text.clone(),
            offset_after_x,
            RpcRef(json!({"p": 101})),
        ))?;
        assert_eq!(popup.doc.as_deref(), Some("Surrogate pair type"));

        let links = block_on(goto_location(
            &document,
            &mut session_id,
            edited_text.clone(),
            offset_after_x,
            GoToKind::Definition,
            RpcRef(json!({"p": 101})),
        ))?;
        assert_eq!(links.len(), 1);

        let trace_children = block_on(lazy_trace_children(
            &document,
            &mut session_id,
            edited_text.clone(),
            offset_after_x,
            RpcRef(json!({"p": 105})),
        ))?;
        assert_eq!(trace_children[0].plain_text(), "declaration uses 'sorry'");

        // 4. Release snapshot refs, keepAlive, and restart document at version 1.
        snapshot.release(&document);
        assert!(snapshot.refs.is_empty());
        document.lean_rpc_keep_alive("sess-2");
        document.restart(restarted_text.clone());
        // Perform a round-trip request so all queued notifications have been processed by Python.
        let _ = block_on(document.lean_rpc_connect(restarted_text.clone()))?;
        assert_eq!(document.synced_version(), 1);

        let log_contents = std::fs::read_to_string(&log_path)?;
        let entries: Vec<Value> = log_contents
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;

        // Check UTF-16 surrogate pair position: "def f : " (8) + "𝕏" (2 UTF-16 units) = character 10.
        let goal_call = entries
            .iter()
            .find(|e| e["rpc"] == "Lean.Widget.getInteractiveGoals" && e["sessionId"] == "sess-2")
            .unwrap();
        assert_eq!(goal_call["position"], json!({"line": 0, "character": 10}));

        // Check $/lean/rpc/release and $/lean/rpc/keepAlive were sent.
        assert!(entries.iter().any(|e| {
            e["notification"] == "$/lean/rpc/release"
                && e["params"]["sessionId"] == "sess-2"
                && e["params"]["refs"].as_array().is_some_and(|r| r.len() == 5)
        }));
        assert!(entries.iter().any(|e| {
            e["notification"] == "$/lean/rpc/keepAlive" && e["params"]["sessionId"] == "sess-2"
        }));

        // Check Document::restart sent didClose followed by didOpen at version 1.
        let did_close_idx = entries
            .iter()
            .position(|e| e["notification"] == "textDocument/didClose")
            .unwrap();
        let reopen_idx = entries
            .iter()
            .rposition(|e| e["notification"] == "textDocument/didOpen")
            .unwrap();
        assert!(reopen_idx > did_close_idx);
        assert_eq!(entries[reopen_idx]["params"]["textDocument"]["version"], 1);
        assert_eq!(
            entries[reopen_idx]["params"]["textDocument"]["text"],
            restarted_text.to_string()
        );
        Ok(())
    }

    #[test]
    fn falls_back_to_plain_goal_when_rpc_returns_method_not_found() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file_path = dir.path().join("Legacy.lean");
        let text = Rope::from("example : True := trivial\n");

        let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
        command.args([
            "-u",
            "-c",
            r#"
import json, sys
stream = sys.stdin.buffer
out = sys.stdout.buffer
def send(obj):
    data = json.dumps(obj).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(data) + data)
    out.flush()

while header := stream.readline():
    length = int(header.split(b":", 1)[1])
    while stream.readline().strip():
        pass
    msg = json.loads(stream.read(length))
    if "id" not in msg:
        continue
    method = msg["method"]
    msg_id = msg["id"]
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"capabilities": {"textDocumentSync": 1}}})
    elif method == "$/lean/plainGoal":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"rendered": "⊢ True", "goals": ["⊢ True"]}})
    elif method == "$/lean/plainTermGoal":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"goal": "True", "range": {"start": {"line": 0, "character": 18}, "end": {"line": 0, "character": 25}}}})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": msg_id, "result": None})
    else:
        send({"jsonrpc": "2.0", "id": msg_id, "error": {"code": -32601, "message": "Method not found"}})
"#,
        ]);

        let client = Client::start(command, dir.path().to_owned(), Value::Null)?;
        let (document, _) =
            client.open_document(&file_path, "lean4", text.clone(), text.clone())?;
        let mut session_id = None;
        let snapshot = block_on(fetch_infoview_snapshot(
            &document,
            &mut session_id,
            text,
            "example : True := ".len(),
        ))?;

        assert!(!snapshot.is_rpc);
        assert_eq!(session_id, None);
        assert_eq!(
            snapshot.plain_goal_fallback,
            Some(PlainGoal {
                rendered: "⊢ True".into(),
                goals: vec!["⊢ True".into()],
            })
        );
        assert_eq!(
            snapshot.plain_term_goal_fallback,
            Some(PlainTermGoal {
                goal: "True".into(),
                range: Range::new(Position::new(0, 18), Position::new(0, 25)),
            })
        );
        Ok(())
    }

    #[test]
    fn deserializes_lean_4_36_server_capabilities() -> Result<()> {
        let caps: lsp_types::ServerCapabilities = serde_json::from_value(json!({
            "callHierarchyProvider": true,
            "codeActionProvider": {
                "codeActionKinds": ["quickfix", "refactor", "source.organizeImports"],
                "resolveProvider": true,
                "workDoneProgress": false
            },
            "colorProvider": { "workDoneProgress": false },
            "completionProvider": { "resolveProvider": true, "triggerCharacters": ["."] },
            "declarationProvider": true,
            "definitionProvider": true,
            "documentHighlightProvider": true,
            "documentSymbolProvider": true,
            "experimental": {
                "moduleHierarchyProvider": {},
                "rpcProvider": { "highlightMatchesProvider": {}, "rpcWireFormat": "v1" }
            },
            "foldingRangeProvider": true,
            "hoverProvider": true,
            "inlayHintProvider": { "resolveProvider": false, "workDoneProgress": false },
            "referencesProvider": true,
            "renameProvider": { "prepareProvider": true },
            "semanticTokensProvider": {
                "full": true,
                "legend": {
                    "tokenModifiers": [
                        "declaration", "definition", "readonly", "static", "deprecated",
                        "abstract", "async", "modification", "documentation", "defaultLibrary"
                    ],
                    "tokenTypes": [
                        "keyword", "variable", "property", "function", "namespace", "type",
                        "class", "enum", "interface", "struct", "typeParameter", "parameter",
                        "enumMember", "event", "method", "macro", "modifier", "comment",
                        "string", "number", "regexp", "operator", "decorator", "leanSorryLike"
                    ]
                },
                "range": true
            },
            "signatureHelpProvider": { "triggerCharacters": [" "], "workDoneProgress": false },
            "textDocumentSync": {
                "change": 2,
                "openClose": true,
                "save": { "includeText": true },
                "willSave": false,
                "willSaveWaitUntil": false
            },
            "typeDefinitionProvider": true,
            "workspaceSymbolProvider": true
        }))?;
        assert!(caps.hover_provider.is_some());
        assert!(caps.semantic_tokens_provider.is_some());
        Ok(())
    }

    #[test]
    fn progress_summary_ignores_fatal_error_kind_and_detects_fatal() {
        let processing_only = vec![FileProgressProcessingInfo {
            range: Range::new(Position::new(4, 0), Position::new(9, 0)),
            kind: Some(FILE_PROGRESS_PROCESSING),
        }];
        assert_eq!(
            format_progress_summary(&processing_only).as_deref(),
            Some("Elaborating L5\u{2013}L10")
        );
        assert!(!has_fatal_progress(&processing_only));

        let fatal_only = vec![FileProgressProcessingInfo {
            range: Range::new(Position::new(0, 0), Position::new(32, 0)),
            kind: Some(FILE_PROGRESS_FATAL_ERROR),
        }];
        assert_eq!(format_progress_summary(&fatal_only), None);
        assert!(has_fatal_progress(&fatal_only));

        let mixed = vec![
            FileProgressProcessingInfo {
                range: Range::new(Position::new(1, 0), Position::new(3, 0)),
                kind: Some(FILE_PROGRESS_FATAL_ERROR),
            },
            FileProgressProcessingInfo {
                range: Range::new(Position::new(10, 0), Position::new(10, 5)),
                kind: Some(FILE_PROGRESS_PROCESSING),
            },
        ];
        assert_eq!(
            format_progress_summary(&mixed).as_deref(),
            Some("Elaborating L11")
        );
        assert!(has_fatal_progress(&mixed));
    }

    #[test]
    fn server_handles_lean_watched_files_registration_and_fatal_progress() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file_path = dir.path().join("Fatal.lean");
        let text = Rope::from("import Missing\n");
        let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
        command.args([
            "-u",
            "-c",
            r#"
import json, sys
stream = sys.stdin.buffer
out = sys.stdout.buffer
def send(obj):
    data = json.dumps(obj).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(data) + data)
    out.flush()

while header := stream.readline():
    length = int(header.split(b":", 1)[1])
    while stream.readline().strip():
        pass
    msg = json.loads(stream.read(length))
    method = msg.get("method")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {"textDocumentSync": 2}}})
    elif method == "initialized":
        send({
            "jsonrpc": "2.0",
            "id": "register_lean_watcher",
            "method": "client/registerCapability",
            "params": {
                "registrations": [{
                    "id": "lean_watcher",
                    "method": "workspace/didChangeWatchedFiles",
                    "registerOptions": {"watchers": [{"globPattern": "**/*.lean"}]}
                }]
            }
        })
    elif "id" not in msg and method == "textDocument/didOpen":
        uri = msg["params"]["textDocument"]["uri"]
        send({
            "jsonrpc": "2.0",
            "method": "$/lean/fileProgress",
            "params": {
                "textDocument": {"uri": uri, "version": 1},
                "processing": [{"kind": 2, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 0}}}]
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "version": 1,
                "diagnostics": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 14}}, "severity": 1, "message": "unknown module prefix 'Missing'"}]
            }
        })
    elif "method" not in msg and msg.get("id") == "register_lean_watcher":
        if "error" in msg:
            sys.exit(2)
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
"#,
            file_path.to_str().unwrap(),
        ]);

        let client = Client::start(command, dir.path().to_owned(), Value::Null)?;
        let (document, refresh) =
            client.open_document(&file_path, "lean4", text.clone(), text.clone())?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        let mut saw_diags = false;
        while std::time::Instant::now() < deadline {
            let _ = refresh.try_recv();
            if let Some(items) = document.take_lean_progress() {
                assert!(has_fatal_progress(&items));
                assert_eq!(format_progress_summary(&items), None);
            }
            if let (_, _, Some(diags)) = document.take_updates(&text) {
                assert_eq!(diags.len(), 1);
                assert!(diags[0].message.contains("Missing"));
                saw_diags = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(saw_diags);
        assert!(client.progress().is_none());
        assert_eq!(client.state(), crate::lsp::SessionState::Ready);
        Ok(())
    }
}
