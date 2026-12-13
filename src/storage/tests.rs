use super::*;

async fn fixture() -> Result<(tempfile::TempDir, Arc<Store>, User, User, String)> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), 4).await?;
    let alice = store
        .user("fixture:alice", "Alice", "alice@example.invalid")
        .await?;
    let bob = store
        .user("fixture:bob", "Bob", "bob@example.invalid")
        .await?;
    let mut annotations = Annotations::default();
    annotations.entries.insert(
        "1".into(),
        Annotation {
            workflow: Some(Workflow::default()),
            ..Default::default()
        },
    );
    annotations
        .entries
        .insert("1:1".into(), Annotation::default());
    let review = ReviewData {
        analysis_id: id(),
        fingerprint: "fixture-fingerprint".into(),
        annotations,
    };
    let aid = store
        .create(
            &alice,
            &id(),
            "Shared fixture",
            "fixture.icas",
            InitialReview {
                review: &review,
                view: &ViewState::default(),
                metadata: &PortableMeta::default(),
            },
        )
        .await?;
    Ok((dir, store, alice, bob, aid))
}
fn command(target: &str, action: Value, expected: u64) -> Command {
    Command {
        command_id: id(),
        target: target.into(),
        action,
        expected,
        parent_version: None,
    }
}

#[tokio::test]
async fn archived_names_remain_reserved_and_imports_preserve_read_only_comments() -> Result<()> {
    let (_dir, s, alice, bob, aid) = fixture().await?;
    s.command(
        aid.clone(),
        alice.clone(),
        command("", json!({"type":"archive"}), 0),
    )
    .await?;
    let snapshot = s.review(&aid, &alice).await?;
    let review: ReviewData = serde_json::from_value(snapshot["review"].clone())?;
    assert!(matches!(
        s.create(
            &bob,
            &id(),
            " SHARED FIXTURE ",
            "fixture.icas",
            InitialReview {
                review: &review,
                view: &ViewState::default(),
                metadata: &Default::default()
            }
        )
        .await
        .unwrap_err()
        .downcast_ref::<AppError>(),
        Some(AppError::Conflict(_))
    ));
    let mut imported = review.clone();
    imported.annotations.mutate(Mutation {
        revision: 0,
        target: "1".into(),
        actor: alice.actor(),
        action: Action::AddComment {
            text: "Recorded externally".into(),
        },
    })?;
    let cid = imported.annotations.entries["1"].comments[0].id.clone();
    let mut meta = PortableMeta::default();
    meta.read_only_comments.insert(cid.clone());
    let imported_id = s
        .create(
            &bob,
            &id(),
            "Imported fixture",
            "fixture.icas",
            InitialReview {
                review: &imported,
                view: &ViewState::default(),
                metadata: &meta,
            },
        )
        .await?;
    assert_ne!(aid, imported_id);
    assert!(
        !s.review(&imported_id, &bob).await?["commentAccess"][&cid]["canEdit"]
            .as_bool()
            .unwrap()
    );
    let edit = command(
        "1",
        json!({"type":"editComment","id":cid,"text":"Replace attribution"}),
        0,
    );
    assert!(matches!(
        s.command(imported_id.clone(), bob.clone(), edit)
            .await
            .unwrap_err()
            .downcast_ref::<AppError>(),
        Some(AppError::Forbidden)
    ));
    s.command(
        imported_id,
        bob,
        command(
            "1",
            json!({"type":"addComment","text":"New owned comment"}),
            0,
        ),
    )
    .await?;
    Ok(())
}
#[tokio::test]
async fn independent_edits_retries_ownership_and_stale_values() -> Result<()> {
    let (_dir, s, alice, bob, aid) = fixture().await?;
    let label = command("1", json!({"type":"rename","label":"Reviewed"}), 0);
    let comment = command("1", json!({"type":"addComment","text":"Check this"}), 0);
    let (l, c) = tokio::join!(
        s.command(aid.clone(), alice.clone(), label.clone()),
        s.command(aid.clone(), bob.clone(), comment.clone())
    );
    l?;
    let added = c?;
    assert_eq!(s.command(aid.clone(), bob.clone(), comment).await?, added);
    let view = s.review(&aid, &alice).await?;
    assert_eq!(view["review"]["annotations"]["labels"]["1"], "Reviewed");
    assert_eq!(
        view["review"]["annotations"]["entries"]["1"]["comments"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let stale = command("1", json!({"type":"rename","label":"Stale"}), 0);
    assert!(matches!(
        s.command(aid.clone(), bob.clone(), stale)
            .await
            .unwrap_err()
            .downcast_ref::<AppError>(),
        Some(AppError::Conflict(_))
    ));
    let cid = added["commentId"].as_str().unwrap();
    let edit = command(
        "1",
        json!({"type":"editComment","id":cid,"text":"Changed"}),
        0,
    );
    assert!(matches!(
        s.command(aid.clone(), alice.clone(), edit.clone())
            .await
            .unwrap_err()
            .downcast_ref::<AppError>(),
        Some(AppError::Forbidden)
    ));
    s.command(aid.clone(), bob.clone(), edit).await?;
    let mut changed = label;
    changed.action["label"] = json!("Reused id");
    assert!(s
        .command(aid.clone(), alice.clone(), changed)
        .await
        .is_err());
    s.publish().await?;
    let events = s.events(0).await?;
    assert_eq!(events.len(), 4);
    s.publish().await?;
    assert!(s
        .events(events.last().unwrap()["sequence"].as_i64().unwrap())
        .await?
        .is_empty());
    Ok(())
}
#[tokio::test]
async fn archive_and_parent_versions_protect_shared_work() -> Result<()> {
    let (_dir, s, alice, bob, aid) = fixture().await?;
    s.command(
        aid.clone(),
        alice.clone(),
        command(
            "1",
            json!({"type":"assign","assignments":{"smeEmail":"sme@example.invalid"}}),
            0,
        ),
    )
    .await?;
    let mut theme = command(
        "1:1",
        json!({"type":"assign","assignments":{"smeEmail":"other@example.invalid"}}),
        0,
    );
    theme.parent_version = Some(0);
    assert!(matches!(
        s.command(aid.clone(), bob.clone(), theme)
            .await
            .unwrap_err()
            .downcast_ref::<AppError>(),
        Some(AppError::Conflict(_))
    ));
    s.command(
        aid.clone(),
        alice.clone(),
        command("", json!({"type":"archive"}), 0),
    )
    .await?;
    assert!(matches!(
        s.command(
            aid.clone(),
            bob.clone(),
            command("1", json!({"type":"addComment","text":"Late"}), 0)
        )
        .await
        .unwrap_err()
        .downcast_ref::<AppError>(),
        Some(AppError::Archived)
    ));
    s.command(
        aid.clone(),
        alice.clone(),
        command("", json!({"type":"restore"}), 1),
    )
    .await?;
    s.command(
        aid.clone(),
        bob.clone(),
        command("1", json!({"type":"reviewer","userId":bob.id}), 0),
    )
    .await?;
    let view = s.review(&aid, &alice).await?;
    assert_eq!(view["reviewers"]["1"]["value"]["userId"], bob.id);
    assert_eq!(
        view["review"]["annotations"]["entries"]["1"]["workflow"]["assignments"]["smeEmail"],
        "sme@example.invalid"
    );
    Ok(())
}
#[tokio::test]
async fn restart_retains_records_and_personal_views() -> Result<()> {
    let (dir, s, alice, bob, aid) = fixture().await?;
    assert_eq!(s.analysis(&aid).await?.owner.id, alice.id);
    assert!(Store::open(dir.path(), 4).await.is_err());
    let view = ViewState {
        detail_drilldown_label: "Alice's view".into(),
        ..Default::default()
    };
    s.save_view(&aid, &alice, &view).await?;
    assert_eq!(
        s.review(&aid, &bob).await?["view"]["detailDrilldownLabel"],
        ""
    );
    drop(s);
    let reopened = Store::open(dir.path(), 4).await?;
    assert_eq!(
        reopened.review(&aid, &alice).await?["view"]["detailDrilldownLabel"],
        "Alice's view"
    );
    reopened.publish().await?;
    assert_eq!(reopened.events(0).await?.len(), 1);
    assert_eq!(reopened.list(" SHARED ", false).await?.len(), 1);
    assert_eq!(
        reopened.list(" SHARED ", false).await?[0].owner.id,
        alice.id
    );
    for (version, action) in [
        json!({"type":"renameAnalysis","name":"Renamed by Bob"}),
        json!({"type":"archive"}),
        json!({"type":"restore"}),
    ]
    .into_iter()
    .enumerate()
    {
        reopened
            .command(
                aid.clone(),
                bob.clone(),
                command("", action, version as u64),
            )
            .await?;
        assert_eq!(reopened.analysis(&aid).await?.owner.id, alice.id);
    }
    drop(reopened);
    let reopened = Store::open(dir.path(), 4).await?;
    let owner = reopened.analysis(&aid).await?.owner;
    assert_eq!(owner.id, alice.id);
    assert_eq!(owner.name, alice.name);
    assert_eq!(owner.email, alice.email);
    Ok(())
}

#[tokio::test]
async fn concurrent_claims_preserve_workflow_fields_and_deleted_comments_stay_deleted() -> Result<()>
{
    let (_dir, s, alice, bob, aid) = fixture().await?;
    let assignments = json!({"smeEmail":"sme@example.invalid","ownerEmail":"owner@example.invalid","eta":"2026-12-01"});
    s.command(
        aid.clone(),
        alice.clone(),
        command("1", json!({"type":"assign","assignments":assignments}), 0),
    )
    .await?;
    let (a, b) = tokio::join!(
        s.command(
            aid.clone(),
            alice.clone(),
            command("1", json!({"type":"reviewer","userId":alice.id}), 0)
        ),
        s.command(
            aid.clone(),
            bob.clone(),
            command("1", json!({"type":"reviewer","userId":bob.id}), 0)
        )
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let snapshot = s.review(&aid, &alice).await?;
    assert_eq!(
        snapshot["review"]["annotations"]["entries"]["1"]["workflow"]["assignments"],
        assignments
    );
    let assigned = snapshot["reviewers"].clone();
    s.command(
        aid.clone(),
        alice.clone(),
        command(
            "1",
            json!({"type":"assign","assignments":{"smeEmail":"changed@example.invalid"}}),
            1,
        ),
    )
    .await?;
    assert_eq!(s.review(&aid, &alice).await?["reviewers"], assigned);
    let add = command(
        "1",
        json!({"type":"addComment","text":"Delete then retry the old delivery"}),
        0,
    );
    let outcome = s.command(aid.clone(), alice.clone(), add.clone()).await?;
    s.command(
        aid.clone(),
        alice.clone(),
        command(
            "1",
            json!({"type":"deleteComment","id":outcome["commentId"]}),
            0,
        ),
    )
    .await?;
    assert_eq!(s.command(aid.clone(), alice.clone(), add).await?, outcome);
    assert!(
        s.review(&aid, &alice).await?["review"]["annotations"]["entries"]["1"]["comments"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "Internal crash-test child; invoked by acknowledged_commit_survives_process_kill"]
async fn crash_child() -> Result<()> {
    let root = std::env::var("CRASH_FIXTURE_ROOT")?;
    let s = Store::open(&root, 4).await?;
    let user = s
        .user("fixture:crash", "Reviewer", "reviewer@example.invalid")
        .await?;
    let mut annotations = Annotations::default();
    annotations.entries.insert(
        "1".into(),
        Annotation {
            workflow: Some(Workflow::default()),
            ..Default::default()
        },
    );
    let review = ReviewData {
        analysis_id: id(),
        fingerprint: "fixture".into(),
        annotations,
    };
    let aid = s
        .create(
            &user,
            &id(),
            "Crash fixture",
            "fixture.icas",
            InitialReview {
                review: &review,
                view: &ViewState::default(),
                metadata: &Default::default(),
            },
        )
        .await?;
    s.command(
        aid.clone(),
        user.clone(),
        command("1", json!({"type":"rename","label":"Acknowledged"}), 0),
    )
    .await?;
    let c = s.connect().await?;
    execute(&c, "BEGIN CONCURRENT").await?;
    c.execute("INSERT INTO users(id,external_id,name,email) VALUES('uncommitted','uncommitted','Never committed','none@example.invalid')",()).await?;
    let mut file = std::fs::File::create(std::path::Path::new(&root).join("ack.json"))?;
    use std::io::Write;
    file.write_all(&serde_json::to_vec(&json!({"aid":aid,"user":user}))?)?;
    file.sync_all()?;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

#[tokio::test]
async fn acknowledged_commit_survives_process_kill() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "storage::tests::crash_child",
            "--nocapture",
        ])
        .env("CRASH_FIXTURE_ROOT", dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while !dir.path().join("ack.json").exists() {
            ensure!(
                child.try_wait()?.is_none(),
                "Crash fixture exited before acknowledgment"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    child.kill().await?;
    child.wait().await?;
    let ack: Value = serde_json::from_reader(std::fs::File::open(dir.path().join("ack.json"))?)?;
    let user: User = serde_json::from_value(ack["user"].clone())?;
    let s = Store::open(dir.path(), 4).await?;
    let snapshot = s.review(ack["aid"].as_str().unwrap(), &user).await?;
    assert_eq!(
        snapshot["review"]["annotations"]["labels"]["1"],
        "Acknowledged"
    );
    assert_eq!(s.users().await?.len(), 1);
    s.publish().await?;
    assert_eq!(s.events(0).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn dashboard_tracks_owner_assignments_and_personal_settings() -> Result<()> {
    let (_dir, s, alice, bob, aid) = fixture().await?;
    let c = s.connect().await?;
    super::dashboard::insert_summaries(
        &c,
        &aid,
        &[
            json!({"entity":"1","parent":"1","label":"Cluster","incidents":10}),
            json!({"entity":"1:1","parent":"1","label":"Theme","incidents":4}),
        ],
    )
    .await?;
    s.command(
        aid.clone(),
        alice.clone(),
        command("1", json!({"type":"reviewer","userId":bob.id}), 0),
    )
    .await?;
    let data = s.dashboard_data(&bob).await?;
    assert_eq!(data["analyses"][0]["owner"]["id"], alice.id);
    assert_eq!(data["assigned"].as_array().unwrap().len(), 2);
    assert!(data["assigned"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["status"] == "Review"));
    assert!(s.dashboard_data(&alice).await?["assigned"]
        .as_array()
        .unwrap()
        .is_empty());
    s.save_dashboard_preferences(
        &bob,
        &json!({"mine":{"archived":true},"expanded":[format!("{aid}:1")]}),
    )
    .await?;
    assert_eq!(
        s.dashboard_preferences(&bob).await?["mine"]["archived"],
        true
    );
    assert_eq!(s.dashboard_preferences(&alice).await?, json!({}));
    s.command(
        aid.clone(),
        alice.clone(),
        command("", json!({"type":"archive"}), 0),
    )
    .await?;
    assert_eq!(
        s.dashboard_data(&bob).await?["analyses"][0]["archived"],
        true
    );
    s.command(
        aid.clone(),
        alice.clone(),
        command("", json!({"type":"restore"}), 1),
    )
    .await?;
    s.command(
        aid.clone(),
        alice.clone(),
        command("1", json!({"type":"reviewer","userId":null}), 1),
    )
    .await?;
    assert!(s.dashboard_data(&bob).await?["assigned"]
        .as_array()
        .unwrap()
        .is_empty());
    Ok(())
}

#[tokio::test]
async fn version_one_dashboard_migration_indexes_only_confirmed_reviewers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    {
        let db = turso::Builder::new_local(dir.path().join("analysis.db").to_str().unwrap())
            .build()
            .await?;
        let c = db.connect()?;
        c.execute_batch(include_str!("schema.sql")).await?;
        c.execute(
            "INSERT INTO users VALUES('a','legacy:a','Alice','a@example.invalid',1)",
            (),
        )
        .await?;
        c.execute("INSERT INTO analyses VALUES('analysis','Legacy','legacy','unread.icas','fingerprint','a',0,0,1)",()).await?;
        c.execute(
            "INSERT INTO deliveries VALUES(42,'legacy-event','analysis','{\"kind\":\"catalog\"}')",
            (),
        )
        .await?;
        for (entity, unconfirmed) in [("1", false), ("2", true)] {
            c.execute(
                "INSERT INTO reviewers VALUES('analysis',?,?,0)",
                params![
                    entity,
                    json!({"userId":"a","recorded":null,"unconfirmed":unconfirmed}).to_string()
                ],
            )
            .await?;
        }
    }
    let s = Store::open(dir.path(), 4).await?;
    let c = s.connect().await?;
    assert_eq!(scalar(&c, "SELECT version FROM schema_version").await?, 6);
    assert_eq!(s.delivery_cursor().await?, 42);
    let events = s.events(41).await?;
    assert_eq!(events[0]["analysisId"], "analysis");
    assert_eq!(events[0]["resourceKind"], "analysis");
    assert_eq!(
        scalar(&c, "SELECT COUNT(*) FROM reviewers WHERE user_id='a'").await?,
        1
    );
    drop(c);
    drop(s);
    let s = Store::open(dir.path(), 4).await?;
    assert_eq!(
        scalar(&s.connect().await?, "SELECT COUNT(*) FROM analyses").await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn dashboard_thousand_analyses_are_paged_without_artifact_reads() -> Result<()> {
    let (_dir, s, alice, bob, aid) = fixture().await?;
    let c = s.connect().await?;
    execute(&c, "BEGIN").await?;
    for i in 0..1000 {
        let key = format!("catalog-{i:04}");
        c.execute("INSERT INTO analyses SELECT ?,?, ?,artifact,fingerprint,creator,archived,version,created FROM analyses WHERE id=?",params![key.clone(),key.clone(),key.clone(),aid.clone()]).await?;
        c.execute("INSERT INTO entities SELECT ?,entity,workflow,workflow_version,label,label_version FROM entities WHERE analysis=?",params![key.clone(),aid.clone()]).await?;
        c.execute(
            "INSERT INTO reviewers(analysis,entity,value,user_id) VALUES(?,'1',?,?)",
            params![
                key.clone(),
                json!(Reviewer {
                    user_id: Some(bob.id.clone()),
                    ..Default::default()
                })
                .to_string(),
                bob.id.clone()
            ],
        )
        .await?;
        super::dashboard::insert_summaries(
            &c,
            &key,
            &[
                json!({"entity":"1","parent":"1","label":"Cluster","incidents":150000}),
                json!({"entity":"1:1","parent":"1","label":"Theme","incidents":20000}),
            ],
        )
        .await?;
    }
    execute(&c, "COMMIT").await?;
    let started = std::time::Instant::now();
    let mut offset = 0;
    let mut analyses = 0;
    let mut entities = 0;
    loop {
        let page = s.dashboard_page(&bob, offset).await?;
        analyses += page["analyses"].as_array().unwrap().len();
        entities += page["assigned"].as_array().unwrap().len();
        match page["nextOffset"].as_i64() {
            Some(next) => offset = next,
            None => break,
        }
    }
    assert_eq!((analyses, entities), (1001, 2000));
    println!(
        "Dashboard 1,001 analyses / 2,000 assigned items: {:?}",
        started.elapsed()
    );
    let started = std::time::Instant::now();
    let mut tasks = vec![];
    for _ in 0..50 {
        let store = s.clone();
        let user = bob.clone();
        tasks.push(tokio::spawn(
            async move { store.dashboard_page(&user, 0).await },
        ));
    }
    for task in tasks {
        assert_eq!(task.await??["assigned"].as_array().unwrap().len(), 500);
    }
    println!(
        "Dashboard 50 simultaneous first-page readers: {:?}",
        started.elapsed()
    );
    assert!(s.dashboard_data(&alice).await?["assigned"]
        .as_array()
        .unwrap()
        .is_empty());
    Ok(())
}

#[tokio::test]
async fn dashboard_backfill_resumes_and_keeps_completed_analyses() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let s = Store::open(dir.path(), 4).await?;
    let user = s
        .user("fixture:backfill", "Reviewer", "reviewer@example.invalid")
        .await?;
    let run = Arc::new(crate::fixtures::run(1200));
    let review = ReviewData::new(&run)?;
    let artifacts = crate::artifacts::Artifacts::new(s.root.clone(), 64 * 1024 * 1024);
    let artifact = artifacts
        .publish(
            run.clone(),
            review.clone(),
            ViewState::default(),
            Default::default(),
        )
        .await?;
    let mut aids = vec![];
    for name in ["Already indexed", "Needs indexing"] {
        aids.push(
            s.create(
                &user,
                &id(),
                name,
                &artifact,
                InitialReview {
                    review: &review,
                    view: &ViewState::default(),
                    metadata: &Default::default(),
                },
            )
            .await?,
        );
    }
    let c = s.connect().await?;
    super::dashboard::insert_summaries(&c, &aids[0], &Store::entity_summaries(&run)).await?;
    // A completed marker must prevent rereading the first artifact after an interruption.
    c.execute(
        "UPDATE analyses SET artifact='not-loaded.icas' WHERE id=?",
        [aids[0].as_str()],
    )
    .await?;
    s.backfill_dashboard(&artifacts).await?;
    let count = scalar(&c, "SELECT COUNT(*) FROM dashboard_entities").await?;
    assert_eq!(scalar(&c, "SELECT COUNT(*) FROM dashboard_ready").await?, 2);
    s.backfill_dashboard(&artifacts).await?;
    assert_eq!(
        scalar(&c, "SELECT COUNT(*) FROM dashboard_entities").await?,
        count
    );
    assert_eq!(count as usize, Store::entity_summaries(&run).len() * 2 + 1);
    Ok(())
}

#[tokio::test]
async fn theme_reviewers_override_inherit_and_conflict_independently() -> Result<()> {
    let (_dir, s, alice, bob, aid) = fixture().await?;
    s.command(
        aid.clone(),
        alice.clone(),
        command("1", json!({"type":"reviewer","userId":alice.id}), 0),
    )
    .await?;
    s.command(
        aid.clone(),
        alice.clone(),
        command("1:1", json!({"type":"reviewer","userId":bob.id}), 0),
    )
    .await?;
    s.command(
        aid.clone(),
        alice.clone(),
        command("1", json!({"type":"reviewer","userId":null}), 1),
    )
    .await?;
    let snapshot = s.review(&aid, &alice).await?;
    assert_eq!(snapshot["reviewers"]["1:1"]["value"]["userId"], bob.id);
    assert!(snapshot["reviewers"]["1"]["value"]["userId"].is_null());
    assert!(s
        .command(
            aid.clone(),
            alice.clone(),
            command("1:1", json!({"type":"reviewer","userId":alice.id}), 0)
        )
        .await
        .is_err());
    s.command(
        aid.clone(),
        alice.clone(),
        command("1:1", json!({"type":"reviewer","inherit":true}), 1),
    )
    .await?;
    let snapshot = s.review(&aid, &alice).await?;
    assert!(snapshot["reviewers"]["1:1"]["value"].is_null());
    assert_eq!(snapshot["reviewers"]["1:1"]["version"], 2);
    s.command(
        aid.clone(),
        alice.clone(),
        command("1:1", json!({"type":"reviewer","userId":null}), 2),
    )
    .await?;
    assert!(s.review(&aid, &alice).await?["reviewers"]["1:1"]["value"].is_object());
    Ok(())
}
#[tokio::test]
async fn published_changes_reach_subscribers_in_sequence_with_live_ones_unnumbered() -> Result<()> {
    let (_dir, s, alice, _bob, aid) = fixture().await?;
    let mut changes = s.subscribe();
    s.publish().await?;
    s.command(aid.clone(), alice.clone(), command("", json!({"type":"archive"}), 0))
        .await?;
    s.announce(Audience::OwnerAndAdmins(alice.id.clone()), json!({"resourceKind":"job"}));
    s.publish().await?;
    let received: Vec<_> = (0..3).map(|_| changes.try_recv().unwrap()).collect();
    assert_eq!(received[0].sequence, Some(1));
    assert_eq!(received[0].value, s.events(0).await?[0]);
    assert_eq!(received[1].sequence, None);
    assert_eq!(received[1].audience, Audience::OwnerAndAdmins(alice.id.clone()));
    assert_eq!(received[2].sequence, Some(2));
    assert_eq!(received[2].value["change"]["kind"], "archive");
    assert!(changes.try_recv().is_err());
    Ok(())
}

/// The assigned-work query as it was before it was split into two index-driven lookups.
async fn assigned_by_full_scan(c: &Connection, user: &User, offset: i64) -> Result<Vec<Value>> {
    let mut rows=c.query("SELECT d.analysis,d.entity,d.parent,COALESCE(e.label,d.label),d.incidents,e.workflow,p.workflow,COALESCE(p.label,pd.label),pd.incidents FROM dashboard_entities d JOIN dashboard_entities pd ON pd.analysis=d.analysis AND pd.entity=d.parent LEFT JOIN reviewers own ON own.analysis=d.analysis AND own.entity=d.entity LEFT JOIN reviewers r ON r.analysis=d.analysis AND r.entity=d.parent JOIN entities e ON e.analysis=d.analysis AND e.entity=d.entity JOIN entities p ON p.analysis=d.analysis AND p.entity=d.parent WHERE CASE WHEN own.value IS NOT NULL AND own.value<>'null' THEN own.user_id ELSE r.user_id END=? ORDER BY d.analysis,CAST(d.parent AS INTEGER),d.entity LIMIT 500 OFFSET ?",params![user.id.clone(),offset]).await?;
    let mut assigned = vec![];
    while let Some(r) = rows.next().await? {
        let own: Option<Workflow> = serde_json::from_str(&r.get::<String>(5)?)?;
        let parent: Option<Workflow> = serde_json::from_str(&r.get::<String>(6)?)?;
        let workflow = own.or(parent).unwrap_or_default();
        assigned.push(json!({"analysisId":r.get::<String>(0)?,"entity":r.get::<String>(1)?,"parent":r.get::<String>(2)?,"label":r.get::<String>(3)?,"incidents":r.get::<i64>(4)?,"status":workflow.status,"parentLabel":r.get::<String>(7)?,"parentIncidents":r.get::<i64>(8)?}));
    }
    Ok(assigned)
}

#[tokio::test]
async fn assigned_work_matches_the_full_scan() -> Result<()> {
    let (_dir, s, alice, bob, aid) = fixture().await?;
    let c = s.connect().await?;
    let workflow = serde_json::to_string(&Some(Workflow::default()))?;
    let reviewer = |user: &User, unconfirmed: bool| {
        json!(Reviewer {
            user_id: Some(user.id.clone()),
            unconfirmed,
            ..Default::default()
        })
        .to_string()
    };
    // Larger runs for timing: ASSIGNED_WORK_ANALYSES=300 cargo test --release assigned_work
    let count: usize = std::env::var("ASSIGNED_WORK_ANALYSES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    let started = std::time::Instant::now();
    execute(&c, "BEGIN").await?;
    for i in 0..count {
        let key = format!("load-{i:03}");
        c.execute("INSERT INTO analyses SELECT ?,?, ?,artifact,fingerprint,creator,archived,version,created FROM analyses WHERE id=?",params![key.clone(),key.clone(),key.clone(),aid.clone()]).await?;
        let mut summaries = vec![];
        // Clusters 1..=30 with 5 themes each; cluster 10 sorts after 9, not after 1.
        for cluster in 1..=30 {
            summaries.push(json!({"entity":cluster.to_string(),"parent":cluster.to_string(),"label":format!("Cluster {cluster}"),"incidents":100}));
            for theme in 1..=5 {
                summaries.push(json!({"entity":format!("{cluster}:{theme}"),"parent":cluster.to_string(),"label":format!("Theme {theme}"),"incidents":10}));
            }
        }
        super::dashboard::insert_summaries(&c, &key, &summaries).await?;
        for summary in &summaries {
            c.execute(
                "INSERT INTO entities(analysis,entity,workflow) VALUES(?,?,?)",
                params![key.clone(), summary["entity"].as_str().unwrap(), workflow.clone()],
            )
            .await?;
        }
        let bob_analysis = i % (count / 4).max(1) == 0 && i / (count / 4).max(1) < 4;
        for cluster in 1..=30 {
            let owner = if bob_analysis && cluster == 1 { &bob } else { &alice };
            c.execute(
                "INSERT INTO reviewers(analysis,entity,value,user_id) VALUES(?,?,?,?)",
                params![key.clone(), cluster.to_string(), reviewer(owner, false), owner.id.clone()],
            )
            .await?;
        }
        if bob_analysis {
            // A theme of Alice's cluster assigned to Bob, one explicitly cleared (inherits
            // the cluster's reviewer) and one with an unconfirmed reviewer (nobody's).
            c.execute("INSERT INTO reviewers(analysis,entity,value,user_id) VALUES(?,'2:1',?,?)", params![key.clone(), reviewer(&bob, false), bob.id.clone()]).await?;
            c.execute("INSERT INTO reviewers(analysis,entity,value,user_id) VALUES(?,'2:2','null',NULL)", [key.clone()]).await?;
            c.execute("INSERT INTO reviewers(analysis,entity,value,user_id) VALUES(?,'3:1',?,NULL)", params![key.clone(), reviewer(&bob, true)]).await?;
        }
    }
    execute(&c, "COMMIT").await?;
    println!("Inserted {count} analyses in {:?}", started.elapsed());

    let mut bob_items = 0;
    let mut offset = 0;
    loop {
        let page = s.dashboard_assigned(&bob, offset).await?;
        let items = page["assigned"].as_array().unwrap();
        assert_eq!(items, &assigned_by_full_scan(&c, &bob, offset).await?);
        bob_items += items.len();
        match page["nextOffset"].as_i64() {
            Some(next) => offset = next,
            None => break,
        }
    }
    // 4 analyses: cluster 1 with its 5 themes, plus theme 2:1.
    assert_eq!(bob_items, 4 * 7);
    for offset in [0, 500] {
        let page = s.dashboard_assigned(&alice, offset).await?;
        assert_eq!(page["assigned"].as_array().unwrap(), &assigned_by_full_scan(&c, &alice, offset).await?);
        // Everything but Bob's 7 items and the unconfirmed theme, in each of Bob's 4 analyses.
        let alice_items = i64::try_from(count * 180 - 4 * 8)?;
        let next = (alice_items > offset + 500).then_some(offset + 500);
        assert_eq!(page["nextOffset"], json!(next));
    }
    if std::env::var("ASSIGNED_WORK_ANALYSES").is_err() {
        return Ok(());
    }

    let runs = 3;
    let started = std::time::Instant::now();
    for _ in 0..runs {
        assigned_by_full_scan(&c, &bob, 0).await?;
    }
    let before = started.elapsed() / runs;
    let started = std::time::Instant::now();
    for _ in 0..runs {
        s.dashboard_assigned(&bob, 0).await?;
    }
    let after = started.elapsed() / runs;
    println!(
        "Assigned work for 28 of {} clusters and themes: full scan {before:?}, by reviewer {after:?}",
        count * 180
    );
    Ok(())
}

#[tokio::test]
async fn merged_clusters_move_their_review_data_to_the_new_cluster() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let s = Store::open(dir.path(), 4).await?;
    let alice = s.user("fixture:alice", "Alice", "alice@example.invalid").await?;
    let bob = s.user("fixture:bob", "Bob", "bob@example.invalid").await?;
    let mut annotations = Annotations::default();
    for key in ["1", "2"] {
        annotations.entries.insert(key.into(), Annotation { workflow: Some(Workflow::default()), ..Default::default() });
    }
    for key in ["1:1", "2:1"] {
        annotations.entries.insert(key.into(), Annotation::default());
    }
    let review = ReviewData { analysis_id: id(), fingerprint: "before".into(), annotations };
    let aid = s
        .create(&alice, &id(), "Merge fixture", "fixture.icas", InitialReview { review: &review, view: &ViewState::default(), metadata: &PortableMeta::default() })
        .await?;
    s.command(aid.clone(), alice.clone(), command("1", json!({"type":"addComment","text":"On cluster 1"}), 0)).await?;
    s.command(aid.clone(), alice.clone(), command("2:1", json!({"type":"addComment","text":"On theme 2.1"}), 0)).await?;
    let mut assign = command("2:1", json!({"type":"assign","assignments":{"smeEmail":"sme@example.invalid"}}), 0);
    assign.parent_version = Some(0);
    s.command(aid.clone(), alice.clone(), assign).await?;
    s.command(aid.clone(), alice.clone(), command("2:1", json!({"type":"reviewer","userId":bob.id}), 0)).await?;
    s.command(aid.clone(), alice.clone(), command("1", json!({"type":"reviewer","userId":alice.id}), 0)).await?;

    // Cluster 1 joins cluster 2 as cluster 3: theme 2:1 becomes 3:1 and 1:1 becomes 3:2.
    let plan = crate::restructure::Plan {
        cluster: crate::model::ClusterId(3),
        moved: vec![("2:1".into(), "3:1".into()), ("1:1".into(), "3:2".into())],
        comments_from: vec!["2".into(), "1".into()],
        removed: vec!["2".into(), "1".into()],
        added: vec!["3".into()],
    };
    let entry = || ("mergeClusters", json!(["C0002", "C0001"]), json!("C0003 Merged"));
    assert!(matches!(
        s.restructure(&bob, false, &aid, &id(), 0, "next.icas", "after", &[], &plan, entry()).await.unwrap_err().downcast_ref::<AppError>(),
        Some(AppError::Forbidden)
    ));
    let command_id = id();
    let outcome = s.restructure(&alice, false, &aid, &command_id, 0, "next.icas", "after", &[], &plan, entry()).await?;
    assert_eq!(outcome["version"], 1);
    assert_eq!(outcome["cluster"], "3");
    // A retried command gets the same answer; an outdated version is refused.
    assert_eq!(s.restructure(&alice, false, &aid, &command_id, 0, "next.icas", "after", &[], &plan, entry()).await?, outcome);
    assert!(s.restructure(&alice, false, &aid, &id(), 0, "other.icas", "after", &[], &plan, entry()).await.is_err());

    let snapshot = s.review(&aid, &alice).await?;
    assert_eq!(snapshot["analysis"]["fingerprint"], "after");
    assert_eq!(snapshot["analysis"]["artifact"], "next.icas");
    let annotations: Annotations = serde_json::from_value(snapshot["review"]["annotations"].clone())?;
    assert_eq!(annotations.entries.keys().collect::<Vec<_>>(), vec!["3", "3:1", "3:2"]);
    assert_eq!(annotations.entries["3"].workflow, Some(Workflow::default()));
    assert_eq!(annotations.entries["3"].comments.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), vec!["On cluster 1"]);
    let theme = &annotations.entries["3:1"];
    assert_eq!(theme.comments.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), vec!["On theme 2.1"]);
    assert!(theme.workflow.is_some(), "the theme keeps its own workflow");
    assert!(!theme.history.is_empty() && theme.history.iter().all(|event| event.target == "3:1"));
    assert!(snapshot["commentAccess"].as_object().unwrap().values().all(|access| access["canEdit"] == true));
    assert_eq!(snapshot["reviewers"]["3:1"]["value"]["userId"], bob.id);
    assert!(snapshot["reviewers"]["3"]["value"]["userId"].is_null(), "the new cluster has no reviewer yet");
    assert!(snapshot["reviewers"].get("1").is_none());
    let audit = snapshot["audit"].as_array().unwrap();
    assert!(audit.iter().any(|event| event["action"] == "mergeClusters" && event["entity"] == "3"));
    Ok(())
}
