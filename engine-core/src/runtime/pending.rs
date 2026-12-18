use crate::domain::TimerDefinition;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

/// A user task that is waiting for external completion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingUserTask {
    pub task_id: Uuid,
    pub instance_id: Uuid,
    pub node_id: String,
    pub assignee: String,
    /// Reference to the token stored in ProcessInstance.tokens
    pub token_id: Uuid,
    pub created_at: crate::WorkflowTimestamp,
    #[serde(default)]
    pub business_key: Option<String>,
}

// ---------------------------------------------------------------------------
// External task item (Camunda-style)
// ---------------------------------------------------------------------------

/// A service task that can be fetched and completed by remote workers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingServiceTask {
    pub id: Uuid,
    pub instance_id: Uuid,
    pub definition_key: Uuid,
    pub node_id: String,
    pub topic: String,
    /// Reference to the token stored in ProcessInstance.tokens
    pub token_id: Uuid,
    #[serde(default)]
    pub business_key: Option<String>,
    /// Snapshot of variables at task creation (for worker fetch-and-lock API).
    /// This is a read-only copy; the authoritative variables live in instance.tokens.
    pub variables_snapshot: HashMap<String, Value>,
    pub created_at: crate::WorkflowTimestamp,
    /// The worker that currently holds the lock (None = unlocked).
    pub worker_id: Option<String>,
    /// When the lock expires (None = not locked).
    pub lock_expiration: Option<crate::WorkflowTimestamp>,
    /// Remaining retries before an incident is created.
    pub retries: i32,
    /// Error message from the last failure.
    pub error_message: Option<String>,
    /// Detailed error information from the last failure.
    pub error_details: Option<String>,
}

// ---------------------------------------------------------------------------
// Pending Timers and Messages
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingTimer {
    pub id: Uuid,
    pub instance_id: Uuid,
    pub node_id: String,
    pub expires_at: crate::WorkflowTimestamp,
    /// Reference to the token stored in ProcessInstance.tokens
    pub token_id: Uuid,
    /// Original timer definition — needed for recurring timers to
    /// compute the next expiry after each trigger.
    #[serde(default)]
    pub timer_def: Option<TimerDefinition>,
    /// Remaining repetitions for RepeatingInterval timers.
    /// None = check timer_def, Some(0) = do not repeat.
    #[serde(default)]
    pub remaining_repetitions: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingMessageCatch {
    pub id: Uuid,
    pub instance_id: Uuid,
    pub node_id: String,
    pub message_name: String,
    /// Reference to the token stored in ProcessInstance.tokens
    pub token_id: Uuid,
}

/// Ein wartender Signal-Catch.
///
/// Signale sind Broadcast: Es gibt keinen Business-Key und keine Korrelation,
/// `correlate_signal` bedient alle Catches mit passendem Namen.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingSignalCatch {
    pub id: Uuid,
    pub instance_id: Uuid,
    pub node_id: String,
    pub signal_name: String,
    /// Reference to the token stored in ProcessInstance.tokens
    pub token_id: Uuid,
}

/// Ein wartender Conditional-Catch.
///
/// Die Bedingung wird am Ende eines jeden Ausführungs-Batches gegen die
/// Instanzvariablen geprüft. `last_result` verhindert, dass ein bereits
/// gefeuerter nicht-unterbrechender Boundary-Catch bei unveränderter
/// Bedingung erneut feuert.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingConditionalCatch {
    pub id: Uuid,
    pub instance_id: Uuid,
    pub node_id: String,
    pub condition: String,
    /// Reference to the token stored in ProcessInstance.tokens
    pub token_id: Uuid,
    /// Ergebnis der letzten Auswertung; nur ein Übergang `false -> true` feuert.
    #[serde(default)]
    pub last_result: bool,
}
