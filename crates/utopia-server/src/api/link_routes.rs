//! 按 id 写两个实体之间的链接（0077）：单条（会话与令牌）、成批与整批撤回（令牌）。
//!
//! 授权与限速借 Review 的那一套（`review_ops::authorize_write`、`within_limit`）：令牌
//! 以主人的身份行事、主人至少是编辑者、令牌有 write scope 且够得着这个库。链接不在
//! 0076 的裁定表里（决定 4），所以不问 `agent_policy`，也没有熔断器
use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use utopia_core::models::Role;
use utopia_core::AppError;
use uuid::Uuid;

use super::graph_routes::require_kb;
use super::review_ops::{self, ReviewCaller, TOKEN_BATCH_MAX};
use crate::auth::SessionOrToken;
use crate::error::ApiResult;
use crate::state::AppState;

#[cfg(test)]
#[path = "link_routes_tests.rs"]
mod tests;

#[derive(Deserialize)]
pub struct LinkBody {
    /// `relation_types.key`，kind 是 relation
    pub predicate: String,
    pub object: Uuid,
    #[serde(default)]
    pub rationale: Option<String>,
}

fn answer(linked: &utopia_store::links::Linked, action_id: Option<Uuid>) -> serde_json::Value {
    json!({ "fact_id": linked.fact_id, "created": linked.created, "action_id": action_id })
}

/// 一条链接：`entity_id` 是主语。会话直接写（审计行，无台账）；令牌写台账行并限速
pub async fn link_entity(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, entity_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<LinkBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let user = caller.user;
    let answered = match caller.pat {
        Some(token) => {
            let caller = ReviewCaller { user, token, kb_id };
            review_ops::authorize_write(&state, &caller).await?;
            review_ops::within_limit(&state, &caller).await?;
            let w = review_ops::token_write(&caller, body.rationale.as_deref(), None, false);
            let (action, linked) = utopia_store::links::link_as_token(
                &state.pool,
                &w,
                entity_id,
                &body.predicate,
                body.object,
            )
            .await?;
            answer(&linked, Some(action.id))
        }
        None => {
            require_kb(&state, &user, kb_id, Role::Editor).await?;
            let linked = utopia_store::links::link_as_person(
                &state.pool,
                kb_id,
                user.id,
                entity_id,
                &body.predicate,
                body.object,
                body.rationale.as_deref(),
            )
            .await?;
            answer(&linked, None)
        }
    };
    state.emit_review(kb_id);
    Ok(Json(answered))
}

#[derive(Deserialize)]
pub struct BatchLink {
    pub subject: Uuid,
    pub predicate: String,
    pub object: Uuid,
}

#[derive(Deserialize)]
pub struct LinkBatchBody {
    pub links: Vec<BatchLink>,
    #[serde(default)]
    pub rationale: Option<String>,
}

/// 只有令牌能成批：批号记在台账里，人的写入不进台账，也就没有可以整批撤回的那一号
fn token_only(caller: SessionOrToken, kb_id: Uuid) -> Result<ReviewCaller, AppError> {
    match caller.pat {
        Some(token) => Ok(ReviewCaller {
            user: caller.user,
            token,
            kb_id,
        }),
        None => Err(AppError::invalid(
            "token_only",
            "batches are written by a token; a signed-in person links one entity at a time",
        )),
    }
}

/// 一批链接（至多 50 条），与 Review 的成批同一个约定：整批的检查先过，之后一条一条来，
/// 一条被拒只是它自己的结果。每一条都过一次限速——批量不是绕开限速的门
pub async fn link_batch(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path(kb_id): Path<Uuid>,
    Json(body): Json<LinkBatchBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let caller = token_only(caller, kb_id)?;
    review_ops::authorize_write(&state, &caller).await?;
    if body.links.is_empty() || body.links.len() > TOKEN_BATCH_MAX {
        return Err(AppError::invalid(
            "batch_size",
            format!("between 1 and {TOKEN_BATCH_MAX} links per batch"),
        )
        .into());
    }
    let batch_id = Uuid::now_v7();
    let w = review_ops::token_write(&caller, body.rationale.as_deref(), Some(batch_id), false);
    let mut outcomes = Vec::with_capacity(body.links.len());
    let mut created = 0usize;
    for l in &body.links {
        let answered = match review_ops::within_limit(&state, &caller).await {
            Ok(()) => {
                utopia_store::links::link_as_token(
                    &state.pool,
                    &w,
                    l.subject,
                    &l.predicate,
                    l.object,
                )
                .await
            }
            Err(e) => Err(e),
        };
        outcomes.push(match answered {
            Ok((action, linked)) => {
                created += linked.created as usize;
                json!({ "subject": l.subject, "object": l.object, "code": null, "error": null,
                        "fact_id": linked.fact_id, "created": linked.created, "action_id": action.id })
            }
            Err(e) => {
                let (code, error) = review_ops::refused(e).await;
                json!({ "subject": l.subject, "object": l.object, "code": code, "error": error,
                        "fact_id": null, "created": null, "action_id": null })
            }
        });
    }
    state.emit_review(kb_id);
    Ok(Json(
        json!({ "batch_id": batch_id, "created": created, "outcomes": outcomes }),
    ))
}

#[derive(Deserialize, Default)]
pub struct RevertBody {
    #[serde(default)]
    pub rationale: Option<String>,
}

/// 整批撤回一批链接：只收回这一批新写的、此刻还活着的。尽力而为，一条一个结果
pub async fn revert_link_batch(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, batch_id)): Path<(Uuid, Uuid)>,
    body: Option<Json<RevertBody>>,
) -> ApiResult<Json<serde_json::Value>> {
    let caller = token_only(caller, kb_id)?;
    review_ops::authorize_write(&state, &caller).await?;
    let facts = utopia_store::links::batch_links(&state.pool, kb_id, batch_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let rationale = body.and_then(|b| b.0.rationale);
    let w = review_ops::token_write(&caller, rationale.as_deref(), Some(batch_id), false);
    let mut outcomes = Vec::with_capacity(facts.len());
    let mut reverted = 0usize;
    for fact_id in facts {
        outcomes.push(match utopia_store::links::revert_link(&state.pool, &w, fact_id).await {
            Ok(action) => {
                reverted += 1;
                json!({ "fact_id": fact_id, "action_id": action.id, "code": null, "error": null })
            }
            Err(e) => {
                let (code, error) = review_ops::refused(e).await;
                json!({ "fact_id": fact_id, "action_id": null, "code": code, "error": error })
            }
        });
    }
    state.emit_review(kb_id);
    Ok(Json(
        json!({ "batch_id": batch_id, "reverted": reverted, "outcomes": outcomes }),
    ))
}
