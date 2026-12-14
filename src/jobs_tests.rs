use super::*;
use crate::fixtures;

fn input() -> Input {
    let mut run = fixtures::run(12);
    run.source.source_path = Some("incident-export.xlsx".into());
    Input {
        column_types: vec![],
        source: run.source,
        mapping: run.mapping,
        settings: run.settings,
        label_style: Default::default(),
        retention_days: None,
    }
}
#[tokio::test]
async fn fifo_restart_cancellation_and_ownership() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), 4).await?;
    let alice = store
        .user("fixture:alice", "Alice", "alice@example.invalid")
        .await?;
    let bob = store
        .user("fixture:bob", "Bob", "bob@example.invalid")
        .await?;
    let mut changes = store.subscribe();
    let first = enqueue(&store, &alice, input()).await?;
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let second = enqueue(&store, &bob, input()).await?;
    assert_eq!(next(&store).await?.unwrap().id, first);
    assert!(change(&store, &first, "queued", "running", None, None).await?);
    assert!(!change(&store, &first, "queued", "running", None, None).await?);
    assert!(cancel(&store, &alice, false, &second).await.is_err());
    // Each state change is announced once, to the job's owner and SysAdmins.
    let announced: Vec<_> = std::iter::from_fn(|| changes.try_recv().ok())
        .map(|c| (c.audience.clone(), c.value["jobId"].as_str().unwrap().to_owned(), c.value["change"]["state"].as_str().unwrap().to_owned()))
        .collect();
    let owner = |user: &crate::storage::User| crate::storage::Audience::OwnerAndAdmins(user.id.clone());
    assert_eq!(
        announced,
        [
            (owner(&alice), first.clone(), "queued".to_owned()),
            (owner(&bob), second.clone(), "queued".to_owned()),
            (owner(&alice), first.clone(), "running".to_owned()),
        ]
    );
    drop(store);
    let store = Store::open(dir.path(), 4).await?;
    interrupted(&store).await?;
    let summary = get(&store, &first).await?.metadata["summary"].clone();
    assert_eq!(summary["sourceFileName"], "incident-export.xlsx");
    assert_eq!(summary["sourceRows"], 12);
    assert_eq!(summary["columnCount"], 3);
    assert!(summary["processedRows"].is_null());
    assert_eq!(get(&store, &first).await?.state, "failed");
    assert_eq!(get(&store, &second).await?.state, "queued");
    assert_eq!(next(&store).await?.unwrap().id, second);
    cancel(&store, &bob, false, &second).await?;
    assert!(next(&store).await?.is_none());
    assert_eq!(list(&store, &alice.id).await?.len(), 1);
    Ok(())
}
#[test]
fn worker_output_reopens_with_immutable_membership() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("input.json");
    let output = dir.path().join("output.icas");
    serde_json::to_writer(std::fs::File::create(&source)?, &input())?;
    worker(&source, &output)?;
    let session = session::decode_session(&std::fs::read(output)?)?;
    assert_eq!(session.run.source.rows.len(), 12);
    session.review.validate(&session.run)?;
    Ok(())
}

#[tokio::test]
async fn a_shorter_retention_applies_when_the_job_ends() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), 4).await?;
    let alice = store.user("fixture:alice", "Alice", "alice@example.invalid").await?;
    let short = enqueue(&store, &alice, Input { retention_days: Some(1), ..input() }).await?;
    let normal = enqueue(&store, &alice, input()).await?;
    assert_eq!(get(&store, &short).await?.metadata["retentionDays"], 1);
    for jid in [&short, &normal] {
        assert!(change(&store, jid, "queued", "running", None, None).await?);
        assert!(change(&store, jid, "running", "finished", Some("artifact"), None).await?);
    }
    let left = |jid: &String| {
        let store = &store;
        let jid = jid.clone();
        async move { Ok::<_, anyhow::Error>(get(store, &jid).await?.expires.unwrap() - crate::storage::now()) }
    };
    assert!((86_000..=86_400).contains(&left(&short).await?));
    assert!(left(&normal).await? > 6 * 86_400);
    Ok(())
}
