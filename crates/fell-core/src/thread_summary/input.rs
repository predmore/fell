//! Prepare a summary from one account and compare cached summaries to current mail.

use super::{CachedThreadSummary, purge_revision};
use crate::ai_policy::{AiDenial, AiFeature, AiPolicy, Locality};
use crate::{AccountId, AiContext, ContextBuilder, Error, Result, Store, ThreadId};

pub enum SummaryPreparation {
    Denied(AiDenial),
    Cached(CachedThreadSummary),
    Generate(SummaryTaskInput),
}

/// Account, thread, harness and context selected for one summary run.
pub struct SummaryTaskInput {
    account: AccountId,
    thread: ThreadId,
    harness_id: String,
    locality: Locality,
    uses_panel_default: bool,
    purge_revision: [u8; 16],
    context: AiContext,
}

impl SummaryTaskInput {
    pub fn account(&self) -> &AccountId {
        &self.account
    }

    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub fn harness_id(&self) -> &str {
        &self.harness_id
    }

    pub fn locality(&self) -> Locality {
        self.locality
    }

    /// The launch must bind the panel harness when policy chose the default.
    pub fn panel_harness(&self) -> Option<&str> {
        self.uses_panel_default.then_some(self.harness_id.as_str())
    }

    pub fn context(&self) -> &AiContext {
        &self.context
    }

    pub(super) fn purge_revision(&self) -> [u8; 16] {
        self.purge_revision
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSummaryStatus {
    pub cached: CachedThreadSummary,
    pub stale: bool,
}

impl Store {
    /// Check consent before gathering mail. Use one snapshot for the settings,
    /// bounded context and cache so a sync can't mix different versions.
    pub fn prepare_thread_summary(
        &self,
        account: &AccountId,
        thread: &ThreadId,
        refresh: bool,
        panel_harness: Option<&str>,
        locality: impl FnOnce(&str) -> Option<Locality>,
    ) -> Result<SummaryPreparation> {
        let read = self.conn.unchecked_transaction()?;
        let policy = self.ai_feature_settings(account, AiFeature::Summary)?;
        let (harness_id, locality) = match policy.policy(panel_harness, locality) {
            AiPolicy::Allowed {
                harness_id,
                locality,
            } => (harness_id, locality),
            AiPolicy::Denied(reason) => return Ok(SummaryPreparation::Denied(reason)),
        };
        let context = ContextBuilder::new(self).build_for_summary_in(&read, account, thread)?;
        if !refresh
            && let Some(cached) = self.cached_thread_summary(account, thread)?
            && !cached.is_stale(context.content_hash())
        {
            return Ok(SummaryPreparation::Cached(cached));
        }
        Ok(SummaryPreparation::Generate(SummaryTaskInput {
            account: account.clone(),
            thread: thread.clone(),
            harness_id,
            locality,
            uses_panel_default: policy.harness_override.is_none(),
            purge_revision: purge_revision(&read, account)?
                .ok_or_else(|| Error::Invalid("Missing summary purge revision".into()))?,
            context,
        }))
    }

    /// Read the saved text without contacting a harness. A stale summary
    /// keeps the citation targets recorded when it was generated.
    pub fn thread_summary_status(
        &self,
        account: &AccountId,
        thread: &ThreadId,
    ) -> Result<Option<ThreadSummaryStatus>> {
        let read = self.conn.unchecked_transaction()?;
        let Some(cached) = self.cached_thread_summary(account, thread)? else {
            return Ok(None);
        };
        let context = ContextBuilder::new(self).build_for_summary_in(&read, account, thread)?;
        let stale = cached.is_stale(context.content_hash());
        Ok(Some(ThreadSummaryStatus { cached, stale }))
    }
}
