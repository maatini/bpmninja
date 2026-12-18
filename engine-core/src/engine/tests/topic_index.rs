//! Topic-Index tests (R2): fetch_and_lock uses the secondary topic index.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use super::super::*;
use crate::domain::ProcessDefinitionBuilder;

fn topic_ids(engine: &WorkflowEngine, topic: &str) -> Vec<uuid::Uuid> {
    engine
        .service_task_topic_index
        .get(topic)
        .map(|set| set.iter().copied().collect())
        .unwrap_or_default()
}

async fn deploy_two_topic_instance(engine: &WorkflowEngine) -> uuid::Uuid {
    let def = ProcessDefinitionBuilder::new("topics_ab")
        .node("start", BpmnElement::StartEvent)
        .node("fork", BpmnElement::ParallelGateway)
        .node(
            "svc_a",
            BpmnElement::ServiceTask {
                topic: "topic_a".into(),
                multi_instance: None,
            },
        )
        .node(
            "svc_b",
            BpmnElement::ServiceTask {
                topic: "topic_b".into(),
                multi_instance: None,
            },
        )
        .node("join", BpmnElement::ParallelGateway)
        .node("end", BpmnElement::EndEvent)
        .flow("start", "fork")
        .flow("fork", "svc_a")
        .flow("fork", "svc_b")
        .flow("svc_a", "join")
        .flow("svc_b", "join")
        .flow("join", "end")
        .build()
        .unwrap();

    let (key, _) = engine.deploy_definition(def).await;
    engine.start_instance(key).await.unwrap()
}

#[tokio::test]
async fn fetch_only_requested_topic_leaves_other_index_untouched() {
    let engine = WorkflowEngine::new();
    deploy_two_topic_instance(&engine).await;

    let ids_a_before = topic_ids(&engine, "topic_a");
    let ids_b_before = topic_ids(&engine, "topic_b");
    assert_eq!(ids_a_before.len(), 1);
    assert_eq!(ids_b_before.len(), 1);

    let locked = engine
        .fetch_and_lock_service_tasks("w", 10, &["topic_a".into()], 60)
        .await;
    assert_eq!(locked.len(), 1);
    assert_eq!(locked[0].topic, "topic_a");
    assert_eq!(locked[0].id, ids_a_before[0]);

    assert_eq!(topic_ids(&engine, "topic_b"), ids_b_before);
    let b_task = engine.pending_service_tasks.get(&ids_b_before[0]).unwrap();
    assert!(b_task.worker_id.is_none());
    assert!(b_task.lock_expiration.is_none());
}

#[tokio::test]
async fn complete_removes_task_from_topic_index() {
    let engine = WorkflowEngine::new();
    deploy_two_topic_instance(&engine).await;

    let locked = engine
        .fetch_and_lock_service_tasks("w", 1, &["topic_a".into()], 60)
        .await;
    assert_eq!(locked.len(), 1);
    let task_id = locked[0].id;

    engine
        .complete_service_task(task_id, "w", HashMap::new())
        .await
        .unwrap();

    assert!(!topic_ids(&engine, "topic_a").contains(&task_id));
    assert!(!engine.pending_service_tasks.contains_key(&task_id));
    assert_eq!(topic_ids(&engine, "topic_b").len(), 1);
}

#[tokio::test]
async fn fetch_and_lock_skips_incident_in_topic_index() {
    let engine = WorkflowEngine::new();
    let def = ProcessDefinitionBuilder::new("inc_idx")
        .node("start", BpmnElement::StartEvent)
        .node(
            "svc",
            BpmnElement::ServiceTask {
                topic: "inc_topic".into(),
                multi_instance: None,
            },
        )
        .node("end", BpmnElement::EndEvent)
        .flow("start", "svc")
        .flow("svc", "end")
        .build()
        .unwrap();

    let (def_key, _) = engine.deploy_definition(def).await;
    engine.start_instance(def_key).await.unwrap();

    let tasks = engine
        .fetch_and_lock_service_tasks("worker", 1, &["inc_topic".into()], 60)
        .await;
    assert_eq!(tasks.len(), 1);
    let task_id = tasks[0].id;

    engine
        .fail_service_task(task_id, "worker", Some(0), Some("Fatal".into()), None)
        .await
        .unwrap();

    assert!(topic_ids(&engine, "inc_topic").contains(&task_id));

    let locked = engine
        .fetch_and_lock_service_tasks("worker2", 10, &["inc_topic".into()], 60)
        .await;
    assert!(locked.is_empty());

    let pending = engine.get_pending_service_tasks();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, task_id);
    assert!(pending[0].retries <= 0);
}

#[tokio::test]
async fn fetch_and_lock_drops_orphaned_index_entries() {
    let engine = WorkflowEngine::new();
    let orphan_id = uuid::Uuid::new_v4();
    engine
        .service_task_topic_index
        .entry("orphan".into())
        .or_default()
        .insert(orphan_id);

    let locked = engine
        .fetch_and_lock_service_tasks("w", 10, &["orphan".into()], 60)
        .await;
    assert!(locked.is_empty());
    assert!(topic_ids(&engine, "orphan").is_empty());
}

#[tokio::test]
async fn restore_service_task_updates_topic_index() {
    let engine = WorkflowEngine::new();
    let svc_id = uuid::Uuid::new_v4();
    engine.restore_service_task(crate::runtime::PendingServiceTask {
        id: svc_id,
        instance_id: uuid::Uuid::new_v4(),
        definition_key: uuid::Uuid::new_v4(),
        node_id: "svc".into(),
        topic: "restore_topic".into(),
        token_id: uuid::Uuid::new_v4(),
        variables_snapshot: HashMap::new(),
        created_at: crate::WorkflowTimestamp::now(),
        worker_id: None,
        lock_expiration: None,
        retries: 3,
        error_message: None,
        error_details: None,
        business_key: None,
    });

    assert_eq!(topic_ids(&engine, "restore_topic"), vec![svc_id]);
}

/// Lock expiration must reflect the duration requested for each topic.
#[tokio::test]
async fn fetch_and_lock_applies_per_topic_lock_durations() {
    let engine = WorkflowEngine::new();
    deploy_two_topic_instance(&engine).await;

    let before = crate::WorkflowTimestamp::now();
    let locked = engine
        .fetch_and_lock_service_tasks_with_durations(
            "w",
            10,
            &[("topic_a".to_string(), 5), ("topic_b".to_string(), 60)],
        )
        .await;
    assert_eq!(locked.len(), 2);

    let expiration = |topic: &str| {
        locked
            .iter()
            .find(|task| task.topic == topic)
            .and_then(|task| task.lock_expiration)
            .expect("locked task with expiration")
    };

    let a_secs = (expiration("topic_a") - before).as_secs();
    let b_secs = (expiration("topic_b") - before).as_secs();
    assert!((4..=6).contains(&a_secs), "topic_a locked for {a_secs}s");
    assert!((59..=61).contains(&b_secs), "topic_b locked for {b_secs}s");
}

/// Extreme durations must be clamped instead of panicking in der Zeitberechnung.
#[tokio::test]
async fn fetch_and_lock_clamps_extreme_lock_durations() {
    let engine = WorkflowEngine::new();
    deploy_two_topic_instance(&engine).await;

    let before = crate::WorkflowTimestamp::now();
    let locked = engine
        .fetch_and_lock_service_tasks_with_durations(
            "w",
            10,
            &[
                ("topic_a".to_string(), i64::MAX),
                ("topic_b".to_string(), -60),
            ],
        )
        .await;
    assert_eq!(locked.len(), 2);

    let expiration = |topic: &str| {
        locked
            .iter()
            .find(|task| task.topic == topic)
            .and_then(|task| task.lock_expiration)
            .expect("locked task with expiration")
    };

    let a_secs = (expiration("topic_a") - before).as_secs();
    let b_secs = (expiration("topic_b") - before).as_secs();
    assert!(
        (3_598..=3_601).contains(&a_secs),
        "clamped to 1h, got {a_secs}s"
    );
    assert_eq!(b_secs, 1, "negative duration clamped to 1s");
}

async fn yield_n(n: usize) {
    for _ in 0..n {
        tokio::task::yield_now().await;
    }
}

async fn deploy_single_task(engine: &WorkflowEngine, topic: &str) -> uuid::Uuid {
    let def = ProcessDefinitionBuilder::new(format!("long_poll_{topic}"))
        .node("start", BpmnElement::StartEvent)
        .node(
            "svc",
            BpmnElement::ServiceTask {
                topic: topic.into(),
                multi_instance: None,
            },
        )
        .node("end", BpmnElement::EndEvent)
        .flow("start", "svc")
        .flow("svc", "end")
        .build()
        .unwrap();
    engine.deploy_definition(def).await.0
}

fn topic_pair(topic: &str) -> (String, i64) {
    (topic.to_string(), 30)
}

#[tokio::test(start_paused = true)]
async fn long_poll_returns_immediately_when_work_exists() {
    let engine = WorkflowEngine::new();
    let key = deploy_single_task(&engine, "ready").await;
    engine.start_instance(key).await.unwrap();

    let start = tokio::time::Instant::now();
    let tasks = engine
        .fetch_and_lock_service_tasks_long_poll(
            "w",
            1,
            &[topic_pair("ready")],
            Duration::from_secs(30),
            Duration::from_secs(30),
        )
        .await;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].worker_id.as_deref(), Some("w"));
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn long_poll_returns_when_a_task_arrives() {
    let engine = Arc::new(WorkflowEngine::new());
    let key = deploy_single_task(&engine, "arrive").await;
    let waiting = engine.clone();
    let start = tokio::time::Instant::now();
    let waiter = tokio::spawn(async move {
        waiting
            .fetch_and_lock_service_tasks_long_poll(
                "w",
                1,
                &[topic_pair("arrive")],
                Duration::from_secs(30),
                Duration::from_secs(60),
            )
            .await
    });

    yield_n(8).await;
    assert!(!waiter.is_finished());
    assert_eq!(start.elapsed(), Duration::ZERO);

    engine.start_instance(key).await.unwrap();
    let tasks = waiter.await.unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].topic, "arrive");
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn long_poll_wakes_when_a_failed_task_is_unlocked() {
    let engine = Arc::new(WorkflowEngine::new());
    let key = deploy_single_task(&engine, "retry").await;
    engine.start_instance(key).await.unwrap();
    let locked = engine
        .fetch_and_lock_service_tasks("w1", 1, &["retry".to_string()], 30)
        .await;
    assert_eq!(locked.len(), 1);

    let waiting = engine.clone();
    let start = tokio::time::Instant::now();
    let waiter = tokio::spawn(async move {
        waiting
            .fetch_and_lock_service_tasks_long_poll(
                "w2",
                1,
                &[topic_pair("retry")],
                Duration::from_secs(30),
                Duration::from_secs(60),
            )
            .await
    });
    yield_n(8).await;
    assert!(!waiter.is_finished());

    engine
        .fail_service_task(locked[0].id, "w1", Some(2), Some("boom".into()), None)
        .await
        .unwrap();
    let tasks = waiter.await.unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].worker_id.as_deref(), Some("w2"));
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn long_poll_times_out_when_empty() {
    let engine = WorkflowEngine::new();
    let start = tokio::time::Instant::now();
    let tasks = engine
        .fetch_and_lock_service_tasks_long_poll(
            "w",
            1,
            &[topic_pair("nothing")],
            Duration::from_millis(250),
            Duration::from_secs(30),
        )
        .await;
    assert!(tasks.is_empty());
    assert_eq!(start.elapsed(), Duration::from_millis(250));
}

#[tokio::test(start_paused = true)]
async fn long_poll_clamps_timeout_to_thirty_seconds() {
    let engine = WorkflowEngine::new();
    let start = tokio::time::Instant::now();
    let tasks = engine
        .fetch_and_lock_service_tasks_long_poll(
            "w",
            1,
            &[topic_pair("nothing")],
            Duration::from_secs(120),
            Duration::from_secs(120),
        )
        .await;
    assert!(tasks.is_empty());
    assert_eq!(start.elapsed(), MAX_SERVICE_TASK_LONG_POLL);
}

#[tokio::test(start_paused = true)]
async fn long_poll_with_zero_timeout_returns_without_waiting() {
    let engine = WorkflowEngine::new();
    let start = tokio::time::Instant::now();
    let tasks = engine
        .fetch_and_lock_service_tasks_long_poll(
            "w",
            1,
            &[topic_pair("nothing")],
            Duration::ZERO,
            Duration::from_secs(30),
        )
        .await;
    assert!(tasks.is_empty());
    assert_eq!(start.elapsed(), Duration::ZERO);
}
