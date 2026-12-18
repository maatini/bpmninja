use std::collections::VecDeque;
use std::sync::Arc;

use uuid::Uuid;

use crate::domain::{BpmnElement, ListenerEvent, Token};
use crate::domain::{EngineError, EngineResult};
use crate::engine::WorkflowEngine;
use crate::runtime::*;
use crate::scripting;

mod completion;
pub(crate) mod helpers;
mod next_action;
mod parallel;

pub(crate) use helpers::{
    find_any_boundary_escalation_event, find_boundary_error_event, find_compensation_handler,
    resolve_next_target,
};

impl WorkflowEngine {
    /// Non-recursive batched execution loop.
    pub(crate) async fn run_instance_batch(
        &self,
        instance_id: Uuid,
        initial_token: Token,
    ) -> EngineResult<()> {
        self.run_instance_batch_with_tokens(instance_id, vec![initial_token])
            .await
    }

    /// Runs a batch starting with multiple tokens (e.g. several conditional
    /// catches that fired at the same time).
    pub(crate) async fn run_instance_batch_with_tokens(
        &self,
        instance_id: Uuid,
        initial_tokens: Vec<Token>,
    ) -> EngineResult<()> {
        let mut queue: VecDeque<Token> = initial_tokens.into_iter().collect();
        let mut step_count: u32 = 0;

        loop {
            while let Some(mut token) = queue.pop_front() {
                step_count += 1;

                // Cooperative scheduling: yield to Tokio every N steps
                if step_count.is_multiple_of(crate::runtime::YIELD_EVERY_N_STEPS) {
                    tokio::task::yield_now().await;
                }

                // Hard abort: prevent infinite BPMN loops
                if step_count > crate::runtime::MAX_EXECUTION_STEPS {
                    tracing::error!(
                        "Instance {} exceeded {} execution steps — aborting (possible infinite loop)",
                        instance_id,
                        crate::runtime::MAX_EXECUTION_STEPS
                    );
                    if let Some(inst_arc) = self.instances.get(&instance_id).await {
                        let mut inst = inst_arc.write().await;
                        inst.state = InstanceState::CompletedWithError {
                            error_code: "EXECUTION_LIMIT_EXCEEDED".to_string(),
                        };
                        inst.completed_at = Some(crate::WorkflowTimestamp::now());
                        inst.push_audit_log(format!(
                            "ABORTED: Exceeded {} execution steps",
                            crate::runtime::MAX_EXECUTION_STEPS
                        ));
                    }
                    self.persist_instance(instance_id).await;
                    return Err(EngineError::ExecutionLimitExceeded(format!(
                        "Instance {} exceeded execution step limit ({})",
                        instance_id,
                        crate::runtime::MAX_EXECUTION_STEPS
                    )));
                }

                let old_snapshot = if let Some(lk) = self.instances.get(&instance_id).await {
                    Some(crate::history::DiffSnapshot::from_instance(
                        &*lk.read().await,
                    ))
                } else {
                    None
                };
                let current_gateway_id = token.current_node.clone();

                let action = match self.execute_step(instance_id, &mut token).await {
                    Ok(action) => action,
                    Err(error) => {
                        if matches!(error, EngineError::DataMappingError(_))
                            && let Some(inst_arc) = self.instances.get(&instance_id).await
                        {
                            let mut instance = inst_arc.write().await;
                            instance.state = InstanceState::CompletedWithError {
                                error_code: "DATA_MAPPING_ERROR".into(),
                            };
                            instance.completed_at = Some(crate::WorkflowTimestamp::now());
                            instance.push_audit_log(error.to_string());
                        }
                        self.persist_instance(instance_id).await;
                        self.emit_event(crate::engine::events::EngineEvent::InstanceChanged);
                        return Err(error);
                    }
                };

                let (event_type, description) = match &action {
                    NextAction::Continue(_) => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Token advanced".to_string(),
                    ),
                    NextAction::ContinueMultiple(_) => (
                        crate::history::HistoryEventType::TokenForked,
                        "Token forked at gateway".to_string(),
                    ),
                    NextAction::WaitForJoin { .. } => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Token arrived at join".to_string(),
                    ),
                    NextAction::WaitForUser(_) => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Waiting for user task".to_string(),
                    ),
                    NextAction::WaitForServiceTask(_) => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Waiting for service task".to_string(),
                    ),
                    NextAction::WaitForTimer(_) => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Waiting for timer".to_string(),
                    ),
                    NextAction::WaitForMessage(_) => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Waiting for message".to_string(),
                    ),
                    NextAction::WaitForSignal(_) => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Waiting for signal".to_string(),
                    ),
                    NextAction::WaitForCondition(_) => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Waiting for condition".to_string(),
                    ),
                    NextAction::WaitForCallActivity { .. } => (
                        crate::history::HistoryEventType::CallActivityStarted,
                        "Spawned call activity".to_string(),
                    ),
                    NextAction::Complete => (
                        crate::history::HistoryEventType::BranchCompleted,
                        "Execution path completed".to_string(),
                    ),
                    NextAction::ErrorEnd { error_code } => (
                        crate::history::HistoryEventType::BranchCompleted,
                        format!("Execution path completed with error '{}'", error_code),
                    ),
                    NextAction::EscalationEnd { escalation_code } => (
                        crate::history::HistoryEventType::EscalationThrown,
                        format!("Escalation '{}' thrown at end event", escalation_code),
                    ),
                    NextAction::SpawnAndContinue { .. } => (
                        crate::history::HistoryEventType::TokenForked,
                        "Escalation handler spawned (non-interrupting)".to_string(),
                    ),
                    NextAction::InterruptScope(_) => (
                        crate::history::HistoryEventType::TokenForked,
                        "Interrupting event subprocess replaced the scope".to_string(),
                    ),
                    NextAction::Terminate => (
                        crate::history::HistoryEventType::BranchCompleted,
                        "Process terminated".to_string(),
                    ),
                    NextAction::WaitForEventGroup(_) => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Waiting for multiple alternative events".to_string(),
                    ),
                    NextAction::MultiInstanceFork { .. } => (
                        crate::history::HistoryEventType::TokenForked,
                        "Spawned Multi-Instance parallel tokens".to_string(),
                    ),
                    NextAction::MultiInstanceNext { .. } => (
                        crate::history::HistoryEventType::TokenAdvanced,
                        "Advanced to next Multi-Instance sequential iteration".to_string(),
                    ),
                };

                self.record_history_event_from_snapshot(
                    instance_id,
                    event_type,
                    &description,
                    crate::history::ActorType::Engine,
                    None,
                    old_snapshot.as_ref(),
                )
                .await;

                let token_id = token.id;
                self.handle_next_action(
                    action,
                    instance_id,
                    token_id,
                    &current_gateway_id,
                    &mut queue,
                )
                .await?;
            } // end while

            // Conditional-Catches werden erst ausgewertet, wenn die Queue leer ist.
            // Die Schleife läuft nur weiter, wenn mindestens ein Catch gefeuert hat;
            // step_count bleibt der gemeinsame Schutz gegen Endlosschleifen.
            let fired = self.fire_conditional_catches(instance_id).await?;
            if fired.is_empty() {
                break;
            }
            queue.extend(fired);
        }

        // Flush persistence for the entire batch
        self.persist_instance(instance_id).await;

        // After batch finishes for this instance, if it completed, check parent
        let mut completed = false;
        let mut error_code_to_propagate = None;
        if let Some(inst_arc) = self.instances.get(&instance_id).await {
            let inst = inst_arc.read().await;
            if matches!(inst.state, InstanceState::Completed) {
                completed = true;
            } else if let InstanceState::CompletedWithError { error_code } = &inst.state {
                completed = true;
                error_code_to_propagate = Some(error_code.clone());
            }
        }
        if completed {
            metrics::counter!("bpmn_instance_completed_total").increment(1);
            metrics::gauge!("bpmn_active_instances").decrement(1.0);
            self.resume_parent_if_needed(instance_id, error_code_to_propagate)
                .await?;
            // Archive to history store and remove from active map
            self.archive_completed_instance(instance_id).await;
        }

        self.emit_event(crate::engine::events::EngineEvent::InstanceChanged);

        Ok(())
    }

    pub(crate) async fn execute_step(
        &self,
        instance_id: Uuid,
        token: &mut Token,
    ) -> EngineResult<NextAction> {
        let def_key = {
            let instance_arc = self
                .instances
                .get(&instance_id)
                .await
                .ok_or(EngineError::NoSuchInstance(instance_id))?;
            let instance = instance_arc.read().await;
            instance.definition_key
        };

        let def = self
            .definitions
            .get(&def_key)
            .ok_or(EngineError::NoSuchDefinition(def_key))?;

        let current_id = token.current_node.clone();
        let element = def
            .get_node(&current_id)
            .ok_or_else(|| EngineError::NoSuchNode(current_id.clone()))?
            .clone();

        let def_clone = Arc::clone(&def);

        crate::engine::data_mappings::enter(token, &def_clone, &current_id)?;

        let mut start_audits = Vec::new();
        scripting::run_node_scripts(
            &self.script_config,
            instance_id,
            token,
            &def_clone,
            &current_id,
            ListenerEvent::Start,
            &mut start_audits,
        )
        .await?;
        if let Some(inst_arc) = self.instances.get(&instance_id).await {
            let mut inst = inst_arc.write().await;
            inst.audit_log.append(&mut start_audits);
            // Only sync variables if a script listener potentially modified them
            if def_clone.listeners.contains_key(&current_id) {
                inst.variables = token.process_variables();
            }
        }

        match &element {
            BpmnElement::StartEvent
            | BpmnElement::TimerStartEvent(_)
            | BpmnElement::MessageStartEvent { .. }
            | BpmnElement::SignalStartEvent { .. } => {
                self.handle_start_event(instance_id, token, &def_clone, &current_id)
                    .await
            }
            BpmnElement::EndEvent => {
                self.handle_end_event(instance_id, token, &def_clone, &current_id)
                    .await
            }
            BpmnElement::TerminateEndEvent => {
                self.handle_terminate_end_event(instance_id, token, &def_clone, &current_id)
                    .await
            }
            BpmnElement::ErrorEndEvent { error_code } => {
                self.handle_error_end_event(instance_id, token, &def_clone, &current_id, error_code)
                    .await
            }
            BpmnElement::UserTask(assignee) => {
                self.handle_user_task(instance_id, token, &def_clone, &current_id, assignee)
                    .await
            }
            BpmnElement::ScriptTask { script, .. } => {
                self.handle_script_task(instance_id, token, &def_clone, &current_id, script)
                    .await
            }
            BpmnElement::SendTask { message_name, .. } => {
                self.handle_send_task(instance_id, token, &def_clone, &current_id, message_name)
                    .await
            }
            BpmnElement::ServiceTask {
                topic,
                multi_instance,
            } => {
                self.handle_service_task(
                    instance_id,
                    token,
                    &def_clone,
                    &current_id,
                    topic,
                    multi_instance.as_ref(),
                )
                .await
            }
            BpmnElement::ParallelGateway => {
                self.handle_parallel_gateway(instance_id, token, &def_clone, &current_id)
                    .await
            }
            BpmnElement::ExclusiveGateway { default } => {
                self.handle_exclusive_gateway(instance_id, token, &def_clone, &current_id, default)
                    .await
            }
            BpmnElement::InclusiveGateway => {
                self.handle_inclusive_gateway(instance_id, token, &def_clone, &current_id)
                    .await
            }
            BpmnElement::ComplexGateway { default, .. } => {
                self.handle_complex_gateway(instance_id, token, &def_clone, &current_id, default)
                    .await
            }
            BpmnElement::EventBasedGateway => {
                self.handle_event_based_gateway(instance_id, token, &def_clone, &current_id)
                    .await
            }
            BpmnElement::TimerCatchEvent(timer_def) => {
                self.handle_timer_catch_event(instance_id, token, &current_id, timer_def)
                    .await
            }
            BpmnElement::MessageCatchEvent { message_name } => {
                self.handle_message_catch_event(instance_id, token, &current_id, message_name)
                    .await
            }
            BpmnElement::SignalCatchEvent { signal_name } => {
                self.handle_signal_catch_event(instance_id, token, &current_id, signal_name)
                    .await
            }
            BpmnElement::ConditionalCatchEvent { condition } => {
                self.handle_conditional_catch_event(instance_id, token, &current_id, condition)
                    .await
            }
            BpmnElement::SignalThrowEvent { signal_name } => {
                self.handle_signal_throw_event(
                    instance_id,
                    token,
                    &def_clone,
                    &current_id,
                    signal_name,
                )
                .await
            }
            BpmnElement::SignalEndEvent { signal_name } => {
                self.handle_signal_end_event(
                    instance_id,
                    token,
                    &def_clone,
                    &current_id,
                    signal_name,
                )
                .await
            }
            BpmnElement::CallActivity { called_element } => {
                self.handle_call_activity(
                    instance_id,
                    token,
                    &def_clone,
                    &current_id,
                    called_element,
                )
                .await
            }
            BpmnElement::EmbeddedSubProcess { start_node_id } => {
                self.handle_embedded_sub_process(token, start_node_id).await
            }
            BpmnElement::SubProcessEndEvent { sub_process_id } => {
                self.handle_sub_process_end_event(token, &def_clone, sub_process_id)
                    .await
            }
            BpmnElement::EscalationEndEvent { escalation_code } => {
                self.handle_escalation_end_event(
                    instance_id,
                    token,
                    &def_clone,
                    &current_id,
                    escalation_code,
                )
                .await
            }
            BpmnElement::EscalationThrowEvent { escalation_code } => {
                self.handle_escalation_throw_event(
                    instance_id,
                    token,
                    &def_clone,
                    &current_id,
                    escalation_code,
                )
                .await
            }
            BpmnElement::CompensationThrowEvent { activity_ref } => {
                self.handle_compensation_throw_event(
                    instance_id,
                    token,
                    &def_clone,
                    &current_id,
                    activity_ref,
                    false,
                )
                .await
            }
            BpmnElement::CompensationEndEvent { activity_ref } => {
                self.handle_compensation_throw_event(
                    instance_id,
                    token,
                    &def_clone,
                    &current_id,
                    activity_ref,
                    true,
                )
                .await
            }
            BpmnElement::LinkThrowEvent { target } => {
                self.handle_link_throw_event(instance_id, token, &def_clone, &current_id, target)
                    .await
            }
            BpmnElement::BoundaryTimerEvent { .. }
            | BpmnElement::BoundaryMessageEvent { .. }
            | BpmnElement::BoundarySignalEvent { .. }
            | BpmnElement::BoundaryConditionalEvent { .. }
            | BpmnElement::BoundaryErrorEvent { .. }
            | BpmnElement::BoundaryEscalationEvent { .. } => {
                self.handle_boundary_event(instance_id, token, &def_clone, &current_id)
                    .await
            }
            BpmnElement::BoundaryCompensationEvent { .. } => {
                // Compensation boundary events are not directly executed —
                // they register handlers when the attached activity completes.
                Ok(NextAction::Complete)
            }
        }
    }
}
