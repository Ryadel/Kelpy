//! Minion mode: a call of another Kelpy, or of any MCP client, carried out here as an answer of its own with one
//! action, in the conversation of that client. The action goes through the same policy as the model's own calls (the
//! conversation's System access and Approval mode, the reasons to ask, the changes that always ask) and shows in the
//! interfaces and the Command log like any other; no model is asked anything. An action waiting for approval is
//! told to the caller, which may ask its client too: the first decision, there or on the minion, counts.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kelpy_common::lock;
use kelpy_providers::{Outcome, StopReason, ToolCall};
use kelpy_storage::{Action, ActionState};
use tokio::sync::{oneshot, watch};

use super::{AnswerState, End, Then, Turns};
use crate::agent::AgentError;
use crate::agent::context::{Budget, action_result};
use crate::events::Event;

/// The model an answer of a minion call is stored with: none wrote it.
pub(crate) const MINION_MODEL: &str = "minion";

/// What a minion call gives back to the client: the action's result, as the model would read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinionResult {
    pub text: String,
    /// The action did not run, or did not succeed.
    pub is_error: bool,
    /// The action as stored, with its state.
    pub action: Action,
}

impl Turns {
    /// The tools a minion serves to its clients: those the model has, but for proposing a plan. A client's note in
    /// the memory says whose it is.
    pub(in crate::agent) fn minion_tools(&self) -> Vec<kelpy_tools::Tool> {
        self.tools
            .list()
            .into_iter()
            .filter(|tool| tool.kind != kelpy_tools::ToolKind::Plans)
            .collect()
    }

    /// Carries out `call` in the conversation `session_id`, the client `author`'s, as an answer of its own after a
    /// message saying `asked`. Busy while an answer is written in that conversation. Runs in a task of its own: a
    /// client that stops waiting cancels nothing, and the action is saved however it ends. Should the action wait
    /// for approval, it is sent to `waiting` meanwhile.
    pub(in crate::agent) async fn minion_call(
        self: &Arc<Self>,
        session_id: i64,
        (asked, author): (String, String),
        call: ToolCall,
        trusted: Arc<AtomicBool>,
        waiting: oneshot::Sender<Action>,
    ) -> Result<MinionResult, AgentError> {
        let (stop, registered) = {
            let mut answers = lock(&self.answers);
            let registered = self.register(&mut answers, session_id)?;
            if let Some(running) = answers.running.get_mut(&session_id) {
                running.author = Some(author);
                running.trusted = Some(trusted);
            }
            registered
        };
        let turns = Arc::clone(self);
        self.tasks
            .spawn(async move {
                let title = asked.clone();
                let turn = match turns
                    .store
                    .call(move |store| store.start_turn(session_id, &asked, &title, MINION_MODEL))
                    .await
                {
                    Ok(turn) => turn,
                    Err(error) => {
                        turns.give_back(session_id, registered.number);
                        return Err(error.into());
                    }
                };
                let (answer, follower) = watch::channel(AnswerState {
                    message: turn.answer,
                    error: None,
                    summarised_through: None,
                    context: None,
                    next: None,
                });
                if let Some(running) = lock(&turns.answers).running.get_mut(&session_id) {
                    running.answer = Some(follower.clone());
                }
                turns.events.publish(Event::SessionChanged {
                    session: turn.session.clone(),
                });
                turns.events.publish(Event::AnswerStarted {
                    session_id,
                    user: turn.user.clone(),
                    answer: follower.borrow().message.clone(),
                });
                let acted = tokio::select! {
                    acted = turns.act(&call, 0, 0, session_id, &answer, &stop) => acted,
                    () = tell_waiting(follower.clone(), call.id.clone(), waiting) => unreachable!(),
                };
                let end = match acted {
                    Ok(()) => End::Answered(Outcome {
                        stop: StopReason::Complete,
                        input_tokens: None,
                        calls: Vec::new(),
                        replay: Vec::new(),
                        tools_refused: false,
                        images_refused: false,
                    }),
                    Err(end) => end,
                };
                let ending = turns.save_end(&answer, &end, 0, false).await;
                turns.give_back(session_id, registered.number);
                Self::close(&answer, &ending, None, Budget::new(0, 1.0), None);
                drop(registered);
                let state = answer.borrow().clone();
                turns.events.publish(Event::AnswerEnded {
                    session_id,
                    message: state.message.clone(),
                    error: state.error.clone(),
                    summarised_through: None,
                    context: None,
                });
                let action = state
                    .message
                    .actions
                    .iter()
                    .rev()
                    .find(|action| action.call_id == call.id)
                    .cloned()
                    .ok_or_else(|| {
                        AgentError::Invalid(
                            state
                                .error
                                .unwrap_or_else(|| "the call was not carried out".to_owned()),
                        )
                    })?;
                Ok(MinionResult {
                    text: action_result(&action),
                    is_error: action.state != ActionState::Done,
                    action,
                })
            })
            .await
            .unwrap_or(Err(AgentError::NotStarted))
    }

    /// Ends the minion call `number` of a conversation: the messages the administrator sent to it meanwhile go back.
    fn give_back(&self, session_id: i64, number: u64) {
        if let Then::End(queued) = self.finish(session_id, number, false)
            && !queued.is_empty()
        {
            let returned = queued.iter().map(super::Queued::shown).collect();
            self.queue_changed(session_id, Vec::new(), returned);
        }
    }
}

/// Sends the action of the call `call_id` to `waiting` once it waits for approval; never ends.
async fn tell_waiting(
    mut answer: watch::Receiver<AnswerState>,
    call_id: String,
    waiting: oneshot::Sender<Action>,
) {
    loop {
        let found = answer
            .borrow_and_update()
            .message
            .actions
            .iter()
            .find(|action| action.call_id == call_id && action.state == ActionState::Waiting)
            .cloned();
        if let Some(action) = found {
            let _ = waiting.send(action);
            break;
        }
        if answer.changed().await.is_err() {
            break;
        }
    }
    std::future::pending().await
}
