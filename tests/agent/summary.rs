//! The summary worker consumes the same long thread that appears in the demo.

use fell_agent::ai::{AiInputId, ScriptedResponse, ScriptedRunner};
use fell_core::{
    ContextBuilder, ContextRole, MessageId, Store, ai_policy::AiFeatureSettings,
    store::context::format_context_hash,
};
use serde_json::json;

use super::*;
use crate::{fixtures, store_actor::StoreClient};

#[test]
fn summary_of_the_demo_offsite_cites_the_final_decision() {
    const FINAL: &str = "offsite-q1-12@fell.test";
    let (notices, _events) = futures::channel::mpsc::unbounded();
    let (client, ready) = StoreClient::spawn(
        || {
            let store = Store::open_in_memory().unwrap();
            let account = fixtures::fixture_account();
            fixtures::seed_if_empty(&store, &account).unwrap();
            let thread = store
                .message(&account.id, &MessageId::new(FINAL))
                .unwrap()
                .unwrap()
                .thread_id;
            assert_eq!(
                store.thread_messages(&account.id, &thread).unwrap().len(),
                12
            );
            store
                .set_ai_feature_settings(
                    &account.id,
                    fell_api::ai::AiFeature::Summary,
                    &AiFeatureSettings {
                        enabled: true,
                        harness_override: None,
                    },
                )
                .unwrap();
            store
                .set_agent_grant(
                    &account.id,
                    "goose",
                    fell_core::AgentGrant::enabled(true, false, false),
                )
                .unwrap();
            let context = ContextBuilder::new(&store)
                .build_for_summary(&account.id, &thread)
                .unwrap();
            let request = SummaryRequest {
                account: AccountId::new(account.id.as_str()),
                thread: ThreadId::new(thread.as_str()),
                refresh: false,
                cancel: SummaryCancel::default(),
            };
            (store, (request, context))
        },
        notices,
    );
    let (request, context) = block_on(ready).unwrap();
    let thread = request.thread.clone();
    let decision = context
        .items
        .iter()
        .find(|item| item.message_id.as_str() == FINAL && item.role == ContextRole::Thread)
        .unwrap();
    for fact in ["Bracken Quay Workshop", "March 18", "$4,800", "9:30"] {
        assert!(
            decision.text.contains(fact),
            "missing {fact} in {}",
            decision.text
        );
    }
    let summary = summarize(
        &client.summaries(),
        request,
        || agent_config::parse("[panel]\nharness = 'goose'\n"),
        |_, work, task| {
            assert!(matches!(
                task.input_ids.as_slice(),
                [AiInputId::Thread(id)] if id == thread.as_str()
            ));
            assert_eq!(
                work.context_hash,
                format_context_hash(context.content_hash())
            );
            ScriptedRunner::new([ScriptedResponse::json(json!({
                "context_hash": work.context_hash,
                "headline": "Offsite logistics are set",
                "bullets": [{
                    "text": "March 18 at Bracken Quay Workshop, 9:30 start, with a $4,800 cap.",
                    "citations": [decision.citation_key, "forged"]
                }],
                "open_questions": [],
                "action_items": [],
                "background": null
            }))])
            .run(task)
        },
    )
    .unwrap();
    let citations = &summary.summary.bullets[0].citations;
    assert_eq!(citations.len(), 1);
    assert_eq!(citations[0].thread_id, thread);
    assert_eq!(citations[0].message_id.as_str(), FINAL);
}
