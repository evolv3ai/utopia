//! 按 id 在两个已有实体之间写一条关系（0077）。
//!
//! 今天每条事实都经抽取进来，两端**按名字**消解；名字正是出问题的地方——一个名字底下
//! 三百多个实体时，「这一个指的是那个词条」没法用一句话说出来。这里两端都是调用方给的
//! id，事实走与抽取、点头同一个门（`graph::insert_fact_on`），不建文档、不消解、不抽取。
//!
//! 撤销要准：令牌的那一行台账记下事实 id 和**这一次是不是它新写的**，撤回只收回新写的。
//! 撞上一条本来就在的活事实（`created = false`）不算这次调用的作为，撤回不碰它——否则
//! 撤一批链接会顺手收回抽取早就写下的同一条事实。

use crate::graph::{FactObject, Validity};
use crate::token_agent_actions::{
    record_applied, token_audit_detail, Proposal, TokenAgentAction, TokenWrite,
};
use sqlx::PgPool;
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

/// 一次写链接的结果。`created = false`：图上已有同一条活事实，什么都没新写
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Linked {
    pub fact_id: Uuid,
    pub predicate_id: Uuid,
    pub created: bool,
}

/// 链接用的关系：这个库里已有的、kind 是 relation 的谓词。路由不建谓词——用哪一个关系
/// 是本体的决定（0077 决定 2）。函数性的谓词也拒：写进去要做时态对账、可能关上别的事实，
/// 那不是「加一条链接」能顺手做的事
async fn link_predicate(conn: &mut sqlx::PgConnection, kb_id: Uuid, key: &str) -> AppResult<Uuid> {
    let row: Option<(Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT id, kind, functional, inverse_functional FROM relation_types
          WHERE kb_id = $1 AND key = $2",
    )
    .bind(kb_id)
    .bind(key)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some((id, kind, false, false)) if kind == "relation" => Ok(id),
        Some((_, kind, _, _)) if kind == "relation" => Err(AppError::invalid(
            "functional_predicate",
            format!("{key} is functional; a link cannot close other facts"),
        )),
        _ => Err(AppError::invalid(
            "unknown_predicate",
            format!("no relation named {key} in this knowledge base"),
        )),
    }
}

/// 两端都是这个库的活实体、不是同一个。锁着两行再写：同时到的一次合并要么在前（这里就
/// 答 `already_merged`），要么等这里提交——链接不会挂在一个刚被并掉的实体上
async fn lock_ends(
    conn: &mut sqlx::PgConnection,
    kb_id: Uuid,
    subject: Uuid,
    object: Uuid,
) -> AppResult<()> {
    if subject == object {
        return Err(AppError::invalid(
            "self_link",
            "an entity cannot be linked to itself",
        ));
    }
    let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, merged_into FROM entities WHERE kb_id = $1 AND id = ANY($2)
          ORDER BY id FOR UPDATE",
    )
    .bind(kb_id)
    .bind(vec![subject, object])
    .fetch_all(&mut *conn)
    .await?;
    if rows.len() != 2 {
        return Err(AppError::NotFound);
    }
    if rows.iter().any(|r| r.1.is_some()) {
        return Err(AppError::CodedConflict {
            code: "already_merged",
            message: "One side was merged into another entity; link the entity it was merged into"
                .into(),
        });
    }
    Ok(())
}

/// 人写的、此刻成立的链接：没有起止，证据就是这个人（`attested_at = None`）
fn now_validity() -> Validity<'static> {
    Validity {
        from: None,
        from_precision: None,
        to: None,
        to_precision: None,
        attested_at: None,
        from_grade: None,
        end_after_period: false,
    }
}

async fn write_on(
    conn: &mut sqlx::PgConnection,
    kb_id: Uuid,
    subject: Uuid,
    predicate: &str,
    object: Uuid,
) -> AppResult<Linked> {
    let predicate_id = link_predicate(conn, kb_id, predicate).await?;
    lock_ends(conn, kb_id, subject, object).await?;
    let (fact_id, created) = crate::graph::insert_fact_on(
        conn,
        kb_id,
        subject,
        Some(predicate_id),
        FactObject::Entity(object),
        now_validity(),
        1.0,
    )
    .await?;
    Ok(Linked {
        fact_id,
        predicate_id,
        created,
    })
}

/// 人亲手写一条链接（0077 决定 6）：事实和审计行（`fact.linked`，actor 是这个人）在一个
/// 事务里。没有台账行——台账记的是令牌 agent 做了什么，人的写入从来不在里面
pub async fn link_as_person(
    pool: &PgPool,
    kb_id: Uuid,
    user_id: Uuid,
    subject: Uuid,
    predicate: &str,
    object: Uuid,
    rationale: Option<&str>,
) -> AppResult<Linked> {
    let mut tx = pool.begin().await?;
    let linked = write_on(&mut tx, kb_id, subject, predicate, object).await?;
    crate::audit::record_on(
        &mut tx,
        Some(kb_id),
        Some(user_id),
        "fact.linked",
        "fact",
        Some(linked.fact_id),
        serde_json::json!({
            "subject": subject, "predicate": predicate, "object": object,
            "created": linked.created, "why": rationale,
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(linked)
}

/// 经令牌写一条链接（0077 决定 4）：事实、台账行（`fact.link`，`applied`）、审计行在一个
/// 事务里，要么都在要么都不在。台账的 payload 存着 `fact_id` 和 `created`，整批撤回只认它们
pub async fn link_as_token(
    pool: &PgPool,
    w: &TokenWrite,
    subject: Uuid,
    predicate: &str,
    object: Uuid,
) -> AppResult<(TokenAgentAction, Linked)> {
    let mut tx = pool.begin().await?;
    let linked = write_on(&mut tx, w.kb_id, subject, predicate, object).await?;
    let mut payload = serde_json::json!({
        "subject": subject, "predicate": predicate, "object": object,
        "fact_id": linked.fact_id, "created": linked.created,
    });
    if let Some(why) = w
        .rationale
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        payload["why"] = serde_json::json!(why);
    }
    let key = linked.fact_id.to_string();
    let action = record_applied(
        &mut tx,
        w,
        &Proposal {
            operation: "fact.link",
            target_kind: "fact",
            target_id: linked.fact_id,
            target_key: &key,
            payload: payload.clone(),
        },
    )
    .await?;
    crate::audit::record_on(
        &mut tx,
        Some(w.kb_id),
        Some(w.owner_id),
        "fact.linked",
        "fact",
        Some(linked.fact_id),
        token_audit_detail(payload, &action),
    )
    .await?;
    tx.commit().await?;
    Ok((action, linked))
}

/// 一批里**这一批新写的**链接的事实 id，按写入次序。这个库的台账里没有哪一行带着这个号：
/// `None`。撞上已有事实的那几条（`created = false`）不在里面
pub async fn batch_links(
    pool: &PgPool,
    kb_id: Uuid,
    batch_id: Uuid,
) -> AppResult<Option<Vec<Uuid>>> {
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM token_agent_actions
                         WHERE kb_id = $1 AND batch_id = $2 AND operation = 'fact.link')",
    )
    .bind(kb_id)
    .bind(batch_id)
    .fetch_one(pool)
    .await?;
    if !known {
        return Ok(None);
    }
    let facts: Vec<Uuid> = sqlx::query_scalar(
        "SELECT target_id FROM token_agent_actions
          WHERE kb_id = $1 AND batch_id = $2 AND operation = 'fact.link' AND outcome = 'applied'
            AND (payload->>'created')::boolean
          ORDER BY created_at, id",
    )
    .bind(kb_id)
    .bind(batch_id)
    .fetch_all(pool)
    .await?;
    Ok(Some(facts))
}

/// 收回一批里的一条链接（0077 决定 5）：事实还活着就 `temporal::retract`（与拒绝同一个
/// 收回），台账行（`fact.link.revert`）与审计行带同一个 `batch_id`，都在一个事务里。
/// 已经不在了（被人拒了、被撤过）是 `already_decided`，什么都不写
pub async fn revert_link(
    pool: &PgPool,
    w: &TokenWrite,
    fact_id: Uuid,
) -> AppResult<TokenAgentAction> {
    let mut tx = pool.begin().await?;
    let live: Option<bool> = sqlx::query_scalar(
        "SELECT invalidated_at IS NULL FROM facts WHERE id = $1 AND kb_id = $2 FOR UPDATE",
    )
    .bind(fact_id)
    .bind(w.kb_id)
    .fetch_optional(&mut *tx)
    .await?;
    match live {
        None => return Err(AppError::NotFound),
        Some(false) => {
            return Err(AppError::CodedConflict {
                code: "already_decided",
                message: "This item was already decided.".into(),
            })
        }
        Some(true) => {}
    }
    crate::temporal::retract(&mut *tx, w.kb_id, fact_id).await?;
    let key = fact_id.to_string();
    let payload = serde_json::json!({ "fact_id": fact_id });
    let action = record_applied(
        &mut tx,
        w,
        &Proposal {
            operation: "fact.link.revert",
            target_kind: "fact",
            target_id: fact_id,
            target_key: &key,
            payload: payload.clone(),
        },
    )
    .await?;
    crate::audit::record_on(
        &mut tx,
        Some(w.kb_id),
        Some(w.owner_id),
        "fact.link_reverted",
        "fact",
        Some(fact_id),
        token_audit_detail(payload, &action),
    )
    .await?;
    tx.commit().await?;
    Ok(action)
}
