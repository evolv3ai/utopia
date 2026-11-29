//! 按 id 写链接（0077）：人写的只有审计行；令牌写的有台账行、过限速；整批撤回只收回
//! 这一批新写的。没有 `UTOPIA_DATABASE_URL` 时跳过。
use axum::http::StatusCode;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::api::review_session_unchanged_tests::Fx;

/// 一个 kind 是 relation 的谓词；`functional` 给真就是一个函数性的
async fn relation(f: &Fx, key: &str, functional: bool) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, key, label, kind, functional)
         VALUES ($1, $2, $3, $3, 'relation', $4)",
    )
    .bind(Uuid::now_v7())
    .bind(f.kb)
    .bind(key)
    .bind(functional)
    .execute(&f.pool)
    .await?;
    Ok(())
}

/// (subject, object) 之间这条关系的活事实有几条
async fn live(f: &Fx, subject: Uuid, object: Uuid) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM facts WHERE kb_id = $1 AND subject_id = $2 AND object_id = $3
            AND invalidated_at IS NULL",
    )
    .bind(f.kb)
    .bind(subject)
    .bind(object)
    .fetch_one(&f.pool)
    .await?)
}

async fn ledger(f: &Fx, operation: &str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM token_agent_actions WHERE kb_id = $1 AND operation = $2",
    )
    .bind(f.kb)
    .bind(operation)
    .fetch_one(&f.pool)
    .await?)
}

fn link(f: &Fx, subject: Uuid) -> String {
    format!("/kbs/{}/entities/{subject}/links", f.kb)
}

async fn run(f: &Fx) -> anyhow::Result<()> {
    relation(f, "close_match", false).await?;
    relation(f, "spouse", true).await?;
    let term = f.entity(f.company_type, "Context window").await?;
    let [a, b, c] = [
        f.entity(f.company_type, "context window").await?,
        f.entity(f.company_type, "context window").await?,
        f.entity(f.company_type, "context window").await?,
    ];
    let body = |object: Uuid| Some(json!({ "predicate": "close_match", "object": object }));

    // 人写：事实与审计行，台账一行不写；再写一次是同一条事实，created = false
    let (status, said) = f
        .call(&f.editor_session, "POST", &link(f, a), body(term))
        .await?;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(
        (&said["created"], &said["action_id"]),
        (&json!(true), &Value::Null)
    );
    let (_, again) = f
        .call(&f.editor_session, "POST", &link(f, a), body(term))
        .await?;
    assert_eq!(
        (again["created"].clone(), again["fact_id"].clone()),
        (json!(false), said["fact_id"].clone())
    );
    assert_eq!(live(f, a, term).await?, 1);
    assert_eq!(ledger(f, "fact.link").await?, 0);
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE kb_id = $1 AND action = 'fact.linked' AND actor_id = $2",
    )
    .bind(f.kb)
    .bind(f.editor)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(audits, 2);
    // 看的人写不了
    let (status, _) = f
        .call(&f.viewer_session, "POST", &link(f, b), body(term))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 拒绝的几种，图上什么都没多
    let (_, write) = f.token(f.editor, "linker", "write", None).await?;
    let (_, read) = f.token(f.editor, "reader", "read", None).await?;
    for (bearer, path, req, code) in [
        (
            &write,
            link(f, b),
            json!({ "predicate": "no_such", "object": term }),
            "unknown_predicate",
        ),
        (
            &write,
            link(f, b),
            json!({ "predicate": "spouse", "object": term }),
            "functional_predicate",
        ),
        (
            &write,
            link(f, b),
            json!({ "predicate": "close_match", "object": b }),
            "self_link",
        ),
        (
            &read,
            link(f, b),
            json!({ "predicate": "close_match", "object": term }),
            "token_read_only",
        ),
    ] {
        let (status, said) = f.call(bearer, "POST", &path, Some(req)).await?;
        assert!(status.is_client_error(), "{code}: {status} {said}");
        assert_eq!(said["code"], json!(code), "{said}");
    }
    sqlx::query("UPDATE entities SET merged_into = $2 WHERE id = $1")
        .bind(c)
        .bind(b)
        .execute(&f.pool)
        .await?;
    let (status, said) = f.call(&write, "POST", &link(f, c), body(term)).await?;
    assert_eq!(
        (status, &said["code"]),
        (StatusCode::CONFLICT, &json!("already_merged"))
    );
    assert_eq!(live(f, b, term).await?, 0);

    // 令牌写：一行 applied 的台账，审计行带着令牌
    let (status, said) = f.call(&write, "POST", &link(f, b), body(term)).await?;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert!(
        said["action_id"].is_string() && said["created"] == json!(true),
        "{said}"
    );
    let detail: Value = sqlx::query_scalar(
        "SELECT detail FROM audit_events WHERE kb_id = $1 AND action = 'fact.linked' AND target_id = $2",
    )
    .bind(f.kb)
    .bind(Uuid::parse_str(said["fact_id"].as_str().unwrap_or_default())?)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(detail["token_name"], json!("linker"));
    assert_eq!(ledger(f, "fact.link").await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_link_is_written_by_id_by_a_person_or_a_token() -> anyhow::Result<()> {
    let Some(f) = Fx::new(false).await? else {
        return Ok(());
    };
    let result = run(&f).await;
    f.cleanup().await?;
    result
}

async fn run_batch(f: &Fx) -> anyhow::Result<()> {
    relation(f, "close_match", false).await?;
    let term = f.entity(f.company_type, "Token").await?;
    let old = f.entity(f.company_type, "token").await?;
    let new = f.entity(f.company_type, "token").await?;
    // 这一条在批之前就在：撤回不该碰它
    let (status, _) = f
        .call(
            &f.editor_session,
            "POST",
            &link(f, old),
            Some(json!({ "predicate": "close_match", "object": term })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);

    let links = json!({ "links": [
        { "subject": old, "predicate": "close_match", "object": term },
        { "subject": new, "predicate": "close_match", "object": term },
        { "subject": new, "predicate": "no_such", "object": term },
    ]});
    let path = format!("/kbs/{}/links/batch", f.kb);
    let (status, said) = f
        .call(&f.editor_session, "POST", &path, Some(links.clone()))
        .await?;
    assert_eq!(
        (status.is_client_error(), &said["code"]),
        (true, &json!("token_only")),
        "{said}"
    );

    let (_, write) = f.token(f.editor, "batcher", "write", None).await?;
    let (status, said) = f.call(&write, "POST", &path, Some(links)).await?;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(said["created"], json!(1), "{said}");
    let codes: Vec<&Value> = said["outcomes"]
        .as_array()
        .map(|o| o.iter().map(|x| &x["code"]).collect())
        .unwrap_or_default();
    assert_eq!(
        codes,
        [&Value::Null, &Value::Null, &json!("unknown_predicate")]
    );
    assert_eq!(
        (live(f, old, term).await?, live(f, new, term).await?),
        (1, 1)
    );

    let batch = said["batch_id"].as_str().unwrap_or_default().to_string();
    let revert = format!("/kbs/{}/links/batches/{batch}/revert", f.kb);
    let (status, said) = f.call(&write, "POST", &revert, None).await?;
    assert_eq!(
        (status, &said["reverted"]),
        (StatusCode::OK, &json!(1)),
        "{said}"
    );
    assert_eq!(
        (live(f, old, term).await?, live(f, new, term).await?),
        (1, 0),
        "only the link the batch created is retracted"
    );
    assert_eq!(ledger(f, "fact.link.revert").await?, 1);
    // 再撤一次：那一条已经不在了
    let (_, said) = f.call(&write, "POST", &revert, None).await?;
    assert_eq!(
        (&said["reverted"], &said["outcomes"][0]["code"]),
        (&json!(0), &json!("already_decided"))
    );
    let (status, _) = f
        .call(
            &write,
            "POST",
            &format!("/kbs/{}/links/batches/{}/revert", f.kb, Uuid::now_v7()),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_link_batch_is_undone_as_a_unit_and_only_what_it_wrote() -> anyhow::Result<()> {
    let Some(f) = Fx::new(false).await? else {
        return Ok(());
    };
    let result = run_batch(&f).await;
    f.cleanup().await?;
    result
}
