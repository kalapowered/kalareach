//! What the core reads out of one gateway connection's stream, how it answers an approval, and how
//! it writes its own operations.
//!
//! A connector's table says how its protocol frames and classifies. Three further statements of a
//! table of an application server a native terminal speaks to are compiled here, once, for the
//! executable that runs: the places in the stream's messages that name the thread the terminal
//! selected, the turn that is running and the request an application cleared; the way an approval
//! the application asked is answered as the response to that request; and the request the core
//! writes for a prompt, a steer and a cancellation. The core reads the places itself and writes
//! the answer and the requests itself; nothing a component says is read or sent.
//!
//! The reading is held with the tables the installation pinned, so a connection is interpreted
//! with what this host installed and nothing travels with the connection.

use std::collections::{BTreeMap, BTreeSet};

use kr_plugin_sdk::connector::{
    AttachmentRoute, ConditionValue, ConnectorManifest, FieldPath, FieldSegment, RequestCondition,
    TemplateHole,
};
use kr_protocol::broker::{ActionProvenance, OfferedDecision};
use kr_protocol::gateway::{NativeMethodClass, RichMethodEntry, RichOperation};
use kr_protocol::ids::UpstreamMethod;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::Nullable;

use crate::broker::gateway::member_at;

/// What the core reads of a request of the terminal's that selects a conversation: where the
/// success reply names the thread, and when the request starts a thread the terminal never shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionPlaces {
    /// Where the success reply names the thread.
    pub thread: FieldPath,
    /// The conditions that make a request one the terminal never shows. A request that meets every
    /// one of them selects nothing. None: every request of the method selects.
    pub hidden_when: Vec<RequestCondition>,
}

/// What the reader makes of one request of a selecting method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestReading {
    /// The request selects the conversation its reply names.
    Selects,
    /// The request starts a thread the terminal never shows.
    Hidden,
    /// The route states conditions and the request cannot be tested against them: the server may
    /// read it as a request the terminal never shows or as one it does, so it is neither.
    Unreadable,
}

impl SelectionPlaces {
    /// Reads one request's message against the route's conditions.
    ///
    /// A route that states none reads every request as a selection, and the message is not
    /// parsed. On a route that states some, a request is hidden when its message holds, at every
    /// condition's place, a value of the same kind and equal to one of the condition's values. A
    /// place the message does not have, a value of another kind (the text `"true"` is not the
    /// boolean) and a number with a fraction do not meet the condition, so a request whose member
    /// is absent or of another type inside an object selects.
    ///
    /// A request whose message is not one the conditions can be read in is [`Unreadable`]: each
    /// member a condition's place begins with must be an object. A server may take a positional
    /// array for the parameters, which names no member, so the marks could be set in it and no
    /// condition would find them. A member repeated inside an object takes its last occurrence
    /// here, as it does in the server that reads the same message as a JSON value first.
    ///
    /// [`Unreadable`]: RequestReading::Unreadable
    #[must_use]
    pub fn read(&self, frame: &[u8]) -> RequestReading {
        if self.hidden_when.is_empty() {
            return RequestReading::Selects;
        }
        let Ok(request) = serde_json::from_slice::<serde_json::Value>(frame) else {
            return RequestReading::Unreadable;
        };
        let readable = self.hidden_when.iter().all(|condition| {
            matches!(
                condition.place.segments.first(),
                Some(FieldSegment::Member { name })
                    if request.get(name).is_some_and(serde_json::Value::is_object)
            )
        });
        if !readable {
            return RequestReading::Unreadable;
        }
        if self
            .hidden_when
            .iter()
            .all(|condition| condition_met(condition, &request))
        {
            RequestReading::Hidden
        } else {
            RequestReading::Selects
        }
    }
}

fn condition_met(condition: &RequestCondition, request: &serde_json::Value) -> bool {
    let Some(held) = member_at(request, &condition.place) else {
        return false;
    };
    condition.values.iter().any(|value| match (value, held) {
        (ConditionValue::Text(wanted), serde_json::Value::String(held)) => wanted == held,
        (ConditionValue::Boolean(wanted), serde_json::Value::Bool(held)) => wanted == held,
        (ConditionValue::Integer(wanted), serde_json::Value::Number(held)) => {
            held.as_i64() == Some(wanted.get())
        }
        _ => false,
    })
}

/// The places a notification names a thread and a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnPlaces {
    /// The notification.
    pub method: UpstreamMethod,
    /// Where it names the thread.
    pub thread: FieldPath,
    /// Where it names the turn.
    pub turn: FieldPath,
}

/// The notification that reports a completed item with its whole text, which of its items are the
/// agent's message, and the places the words are read at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordsRoute {
    /// The notification.
    pub method: UpstreamMethod,
    /// The conditions an item meets to be the agent's message; none picks every item.
    pub when: Vec<RequestCondition>,
    /// Where the thread, the application's identifier for the item and the text are.
    pub places: crate::broker::semantic::WordsPlaces,
}

impl WordsRoute {
    /// Returns true when the reported item is the agent's message: it meets every condition of the
    /// route, as the notification's whole message reads them. A route that states none picks every
    /// item the method reports.
    #[must_use]
    pub fn picks(&self, frame: &serde_json::Value) -> bool {
        self.when
            .iter()
            .all(|condition| condition_met(condition, frame))
    }
}

/// How the application reads the answer to an approval it asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerShape {
    /// The requests that ask for a decision.
    pub methods: BTreeSet<UpstreamMethod>,
    /// The member of the response's result that carries the decision.
    pub result_member: String,
    /// The value the application reads for each decision, by the decision's identifier.
    pub values: BTreeMap<String, String>,
    /// The decisions a person is offered, in the table's order and labelled as the package's
    /// answer action labels them.
    pub offered: Vec<OfferedDecision>,
}

/// How the application spells one of the core's operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationTemplate {
    /// The method that carries it, as the wire names it.
    pub method: UpstreamMethod,
    /// The request's parameters, with a hole where each value the core supplies goes.
    pub params: serde_json::Value,
    /// Where the reply names the turn the operation started, from the root of the reply.
    pub reply_turn: Option<FieldPath>,
    /// Where the files of a prompt go in the parameters, where the table says it.
    pub attachments: Option<AttachmentRoute>,
}

/// What the core has to put into the holes of an operation's template.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fill<'a> {
    /// The conversation the operation acts in.
    pub thread: Option<&'a str>,
    /// The turn the operation acts on.
    pub turn: Option<&'a str>,
    /// The text the operation carries.
    pub text: Option<&'a str>,
    /// The path of each file the operation carries, in the order the person attached them.
    pub attachments: &'a [&'a str],
}

/// Why a template cannot be written for what the core holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unwritable {
    /// The template has a hole the core has no value for.
    NoValueFor(TemplateHole),
    /// The operation carries files and the table states no place for them.
    NoPlaceForFiles,
    /// The operation carries files and the array the table names for them is not in the request.
    NoArrayForFiles,
}

impl OperationTemplate {
    /// Writes the request's parameters, with each hole filled by a JSON string and the files the
    /// operation carries appended, in the order given, to the array the table names for them.
    ///
    /// # Errors
    ///
    /// Returns the first hole the core has no value for, so an operation that would go out with a
    /// part missing is refused before anything is written. It also refuses an operation that
    /// carries files when the table states no place for them or the array it names is not in the
    /// request: the files are never dropped.
    pub fn expand(&self, fill: Fill<'_>) -> Result<serde_json::Value, Unwritable> {
        let mut params = fill_in(&self.params, fill, None)?;
        if fill.attachments.is_empty() {
            return Ok(params);
        }
        let route = self
            .attachments
            .as_ref()
            .ok_or(Unwritable::NoPlaceForFiles)?;
        let files = fill
            .attachments
            .iter()
            .map(|path| fill_in(&route.item, fill, Some(path)))
            .collect::<Result<Vec<_>, _>>()?;
        array_at(&mut params, &route.into)
            .ok_or(Unwritable::NoArrayForFiles)?
            .extend(files);
        Ok(params)
    }
}

/// Follows a table path of member names to an array of the parameters.
fn array_at<'a>(
    value: &'a mut serde_json::Value,
    path: &FieldPath,
) -> Option<&'a mut Vec<serde_json::Value>> {
    let mut current = value;
    for segment in &path.segments {
        let FieldSegment::Member { name } = segment else {
            return None;
        };
        current = current.as_object_mut()?.get_mut(name)?;
    }
    current.as_array_mut()
}

/// Fills the holes of a template. The path of one file fills the `attachment_path` hole, and only
/// while the item that holds it is written; the hole has no value anywhere else.
fn fill_in(
    value: &serde_json::Value,
    fill: Fill<'_>,
    attachment: Option<&str>,
) -> Result<serde_json::Value, Unwritable> {
    if let Some(hole) = TemplateHole::of(value) {
        let given = match hole {
            TemplateHole::ThreadId => fill.thread,
            TemplateHole::TurnId => fill.turn,
            TemplateHole::Text => fill.text,
            TemplateHole::AttachmentPath => attachment,
        };
        return given
            .map(|text| serde_json::Value::String(text.to_owned()))
            .ok_or(Unwritable::NoValueFor(hole));
    }
    Ok(match value {
        serde_json::Value::Object(members) => serde_json::Value::Object(
            members
                .iter()
                .map(|(name, member)| {
                    fill_in(member, fill, attachment).map(|member| (name.clone(), member))
                })
                .collect::<Result<_, _>>()?,
        ),
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| fill_in(item, fill, attachment))
                .collect::<Result<_, _>>()?,
        ),
        other => other.clone(),
    })
}

/// What one connection's table says the core reads out of its stream, how it answers and how it
/// writes its own operations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// The terminal's requests whose success reply names the thread it selected, where, and when
    /// such a request selects nothing.
    pub selections: BTreeMap<UpstreamMethod, SelectionPlaces>,
    /// The messages after which the terminal has no thread selected, and where they name it.
    pub leaves: BTreeMap<UpstreamMethod, FieldPath>,
    /// The notification that a turn started.
    pub turn_started: Option<TurnPlaces>,
    /// The notification that a turn ended.
    pub turn_ended: Option<TurnPlaces>,
    /// The notification that a request was answered or cleared, and where it names the request.
    pub request_resolved: Option<(UpstreamMethod, FieldPath)>,
    /// The notification that reports a completed item, where the table names the agent's own
    /// words. It stands only in a table the package check has held to selecting a thread and to
    /// routing both ends of a turn.
    pub agent_message: Option<WordsRoute>,
    /// How an approval is answered, where the table answers any as a response.
    pub answers: Option<AnswerShape>,
    /// How each of the core's operations is spelled, for the ones the table declares.
    pub operations: BTreeMap<RichOperation, OperationTemplate>,
}

impl Reading {
    /// Compiles a table's reading, naming each method as the wire does.
    ///
    /// `offered` is the decisions a person is offered, labelled. A method the table routes under
    /// no wire name is left out: the package check refuses such a table before it is installed.
    #[must_use]
    pub fn compile(table: &ConnectorManifest, offered: Vec<OfferedDecision>) -> Self {
        let wire = |method: &kr_plugin_sdk::ids::MethodName| {
            table
                .routes
                .iter()
                .find(|route| &route.method == method)
                .and_then(|route| UpstreamMethod::new(route.wire_name.as_str()).ok())
        };
        let mut reading = Self::default();
        if let Some(observation) = table.observation.as_ref() {
            for selection in &observation.selections {
                if let Some(method) = wire(&selection.method) {
                    reading.selections.insert(
                        method,
                        SelectionPlaces {
                            thread: selection.thread.clone(),
                            hidden_when: selection.hidden_when.clone(),
                        },
                    );
                }
            }
            for leave in &observation.leaves {
                if let Some(method) = wire(&leave.method) {
                    reading.leaves.insert(method, leave.thread.clone());
                }
            }
            let turn = |route: &kr_plugin_sdk::connector::TurnRoute| {
                wire(&route.method).map(|method| TurnPlaces {
                    method,
                    thread: route.thread.clone(),
                    turn: route.turn.clone(),
                })
            };
            reading.turn_started = observation.turn_started.as_ref().and_then(turn);
            reading.turn_ended = observation.turn_ended.as_ref().and_then(turn);
            reading.request_resolved = observation.request_resolved.as_ref().and_then(|route| {
                wire(&route.method).map(|method| (method, route.request_id.clone()))
            });
            reading.agent_message = observation.agent_message.as_ref().and_then(|route| {
                wire(&route.method).map(|method| WordsRoute {
                    method,
                    when: route.when.clone(),
                    places: crate::broker::semantic::WordsPlaces {
                        thread: route.thread.clone(),
                        message: route.message.clone(),
                        text: route.text.clone(),
                    },
                })
            });
        }
        if let Some(operations) = table.operations.as_ref() {
            for (operation, declared) in [
                (RichOperation::PromptSubmit, &operations.prompt_submit),
                (RichOperation::PromptQueue, &operations.prompt_queue),
                (RichOperation::TurnSteer, &operations.turn_steer),
                (RichOperation::TurnCancel, &operations.turn_cancel),
            ] {
                if let Some(route) = declared
                    && let Some(method) = wire(&route.method)
                {
                    reading.operations.insert(
                        operation,
                        OperationTemplate {
                            method,
                            params: route.params.clone(),
                            reply_turn: route.reply_turn.clone(),
                            attachments: route.attachments.clone(),
                        },
                    );
                }
            }
        }
        if let Some(response) = table.decision_response.as_ref() {
            reading.answers = Some(AnswerShape {
                methods: response.answers.iter().filter_map(wire).collect(),
                result_member: response.result_member.clone(),
                values: response
                    .decisions
                    .iter()
                    .map(|entry| (entry.decision.to_string(), entry.value.clone()))
                    .collect(),
                offered,
            });
        }
        reading
    }

    /// Returns true when a notification of `method` is one the stream's reader, which parses the
    /// frame under the broker's lock, reads something out of: a turn that started or ended, a
    /// conversation that ended, or a request that was cleared.
    ///
    /// The method of the agent's own words is not one. A table gives each method one role, and the
    /// words' frame is parsed by the words' own reader, outside the lock: a method that is true here
    /// would have every frame of it parsed under the lock as well, up to the frame's limit, for a
    /// result nothing uses.
    #[must_use]
    pub fn reads_notification(&self, method: &UpstreamMethod) -> bool {
        [&self.turn_started, &self.turn_ended]
            .into_iter()
            .flatten()
            .any(|places| &places.method == method)
            || self.leaves.contains_key(method)
            || self
                .request_resolved
                .as_ref()
                .is_some_and(|(resolved, _)| resolved == method)
    }

    /// Returns the reading of a hand-made rich table, which spells each operation the table lists
    /// the way the fixture upstreams of the cases read it: the prompt's text under `text`, and the
    /// turn a steer and a cancellation act on under `turn_id`.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn spelling(rich: &kr_protocol::gateway::RichMethodTable) -> Self {
        let hole = |name: &str| serde_json::json!({ TemplateHole::MEMBER: name });
        let mut reading = Self::default();
        for entry in &rich.entries {
            let Some(operation) = entry.operation.as_ref().copied() else {
                continue;
            };
            let params = match operation {
                RichOperation::PromptSubmit | RichOperation::PromptQueue => {
                    serde_json::json!({ "draft_id": null, "text": hole("text") })
                }
                RichOperation::TurnSteer => {
                    serde_json::json!({ "text": hole("text"), "turn_id": hole("turn_id") })
                }
                RichOperation::TurnCancel => serde_json::json!({ "turn_id": hole("turn_id") }),
                RichOperation::ApprovalRespond | RichOperation::PluginAction => continue,
            };
            reading.operations.insert(
                operation,
                OperationTemplate {
                    method: entry.method.clone(),
                    params,
                    reply_turn: Some(FieldPath {
                        segments: ["result", "turn_id"]
                            .into_iter()
                            .map(|name| kr_plugin_sdk::connector::FieldSegment::Member {
                                name: name.to_owned(),
                            })
                            .collect(),
                    }),
                    attachments: None,
                },
            );
        }
        reading
    }

    /// Returns true when the table says the core reads anything out of the stream.
    ///
    /// The agent's own words count here, though [`Self::reads_notification`] leaves their method
    /// out: a table that only routes the words still says the core reads the stream, and the
    /// evidence of service is renewed from it.
    #[must_use]
    pub fn reads_the_stream(&self) -> bool {
        !self.selections.is_empty()
            || !self.leaves.is_empty()
            || self.turn_started.is_some()
            || self.turn_ended.is_some()
            || self.request_resolved.is_some()
            || self.agent_message.is_some()
    }

    /// Returns the rich method table's entries: exactly the operations the table declares, each
    /// as the mutation it is, ordered by method.
    ///
    /// A table that declares no operation lists none, and every rich invocation is refused as
    /// unknown.
    #[must_use]
    pub fn rich_entries(&self) -> Vec<RichMethodEntry> {
        let mut entries: Vec<RichMethodEntry> = self
            .operations
            .iter()
            .map(|(operation, template)| RichMethodEntry {
                method: template.method.clone(),
                class: NativeMethodClass::Mutation,
                required_right: match operation {
                    RichOperation::TurnCancel => ActionRight::AgentCancel,
                    RichOperation::ApprovalRespond => ActionRight::AgentApprovalRespond,
                    RichOperation::PromptSubmit
                    | RichOperation::PromptQueue
                    | RichOperation::TurnSteer
                    | RichOperation::PluginAction => ActionRight::AgentPrompt,
                },
                operation: Nullable::from(Some(*operation)),
                provenance: ActionProvenance::UpstreamTypedRpc,
            })
            .collect();
        entries.sort_by(|first, second| first.method.cmp(&second.method));
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::semantic::WordsPlaces;

    fn path(name: &str) -> FieldPath {
        FieldPath {
            segments: vec![FieldSegment::Member {
                name: name.to_owned(),
            }],
        }
    }

    fn method(name: &str) -> UpstreamMethod {
        UpstreamMethod::new(name).expect("a method")
    }

    /// The method of the agent's own words is read by the words' own reader, outside the broker's
    /// lock: the stream's reader, which parses a frame under it, takes no frame of that method.
    /// The table still reads the stream, so the evidence of service is renewed from it.
    #[test]
    fn the_words_method_is_not_one_the_stream_reader_parses_under_the_lock() {
        let words = method("item/completed");
        let started = method("turn/started");
        let reading = Reading {
            turn_started: Some(TurnPlaces {
                method: started.clone(),
                thread: path("threadId"),
                turn: path("turnId"),
            }),
            agent_message: Some(WordsRoute {
                method: words.clone(),
                when: Vec::new(),
                places: WordsPlaces {
                    thread: path("threadId"),
                    message: path("itemId"),
                    text: path("text"),
                },
            }),
            ..Reading::default()
        };
        assert!(
            !reading.reads_notification(&words),
            "a frame of the words' method is not parsed by the stream's reader"
        );
        assert!(
            reading.reads_notification(&started),
            "a method the stream's reader does read still is"
        );
        let only_words = Reading {
            turn_started: None,
            ..reading
        };
        assert!(
            only_words.reads_the_stream(),
            "a table that only routes the words still reads the stream"
        );
    }
}
