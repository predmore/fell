//! Account consent for one-shot tasks. The client resolves harnesses before launch.

use rusqlite::{OptionalExtension, params};

use crate::{AccountId, Error, Result, Store};

use fell_api::ai::valid_harness_id;
pub use fell_api::ai::{AiFeature, Locality};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ai_feature_settings (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    feature TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    harness_override TEXT,
    PRIMARY KEY (account_id, feature)
);";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiDenial {
    FeatureDisabled,
    NoHarness,
    UnknownHarness,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiPolicy {
    Allowed {
        harness_id: String,
        locality: Locality,
    },
    Denied(AiDenial),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiFeatureSettings {
    pub enabled: bool,
    pub harness_override: Option<String>,
}

impl AiFeatureSettings {
    /// Resolve a saved choice with the client's current harness configuration.
    /// An unavailable override never falls back to a different harness.
    pub fn policy(
        &self,
        panel_harness: Option<&str>,
        locality: impl FnOnce(&str) -> Option<Locality>,
    ) -> AiPolicy {
        if !self.enabled {
            return AiPolicy::Denied(AiDenial::FeatureDisabled);
        }
        let Some(id) = self.harness_override.as_deref().or(panel_harness) else {
            return AiPolicy::Denied(AiDenial::NoHarness);
        };
        let Some(locality) = locality(id) else {
            return AiPolicy::Denied(AiDenial::UnknownHarness);
        };
        AiPolicy::Allowed {
            harness_id: id.to_owned(),
            locality,
        }
    }
}

impl Store {
    /// An account without explicit consent for this feature is disabled.
    pub fn ai_feature_settings(
        &self,
        account: &AccountId,
        feature: AiFeature,
    ) -> Result<AiFeatureSettings> {
        Ok(self
            .conn
            .query_row(
                "SELECT enabled, harness_override FROM ai_feature_settings
                 WHERE account_id = ?1 AND feature = ?2",
                params![account.as_str(), feature.as_str()],
                |row| {
                    Ok(AiFeatureSettings {
                        enabled: row.get(0)?,
                        harness_override: row.get(1)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn set_ai_feature_settings(
        &self,
        account: &AccountId,
        feature: AiFeature,
        settings: &AiFeatureSettings,
    ) -> Result<()> {
        if settings
            .harness_override
            .as_deref()
            .is_some_and(|id| !valid_harness_id(id))
        {
            return Err(Error::Invalid(
                "Harness IDs use lowercase letters, digits and hyphens".into(),
            ));
        }
        let tx = crate::store::immediate_transaction(&self.conn)?;
        crate::agent::require_account(&tx, account)?;
        tx.execute(
            "INSERT INTO ai_feature_settings (account_id, feature, enabled, harness_override)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account_id, feature) DO UPDATE SET
                 enabled = excluded.enabled, harness_override = excluded.harness_override",
            params![
                account.as_str(),
                feature.as_str(),
                settings.enabled,
                settings.harness_override,
            ],
        )?;
        if feature == AiFeature::Triage && !settings.enabled {
            crate::triage_suggestions::disable_triage_batch(&tx, account)?;
        }
        tx.commit()?;
        self.seal_private_files()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Account, AgentGrant, BackendKind};

    fn account(id: &str) -> Account {
        Account {
            id: AccountId(id.into()),
            display_name: id.into(),
            email: format!("{id}@example.test"),
            backend_kind: BackendKind::Bridge,
        }
    }

    #[test]
    fn opening_a_pre_policy_store_never_grants_task_consent() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("mail.db");
        let account = account("work");
        {
            let store = Store::open(&db).unwrap();
            store.upsert_account(&account).unwrap();
            store
                .set_agent_grant(&account.id, "codex", AgentGrant::enabled(true, true, true))
                .unwrap();
            store
                .conn
                .execute("DROP TABLE ai_feature_settings", [])
                .unwrap();
        }
        let store = Store::open(&db).unwrap();
        assert!(store.agent_grant(&account.id, "codex").unwrap().read);
        for feature in AiFeature::ALL {
            let settings = store.ai_feature_settings(&account.id, feature).unwrap();
            assert_eq!(
                settings.policy(Some("codex"), |_| Some(Locality::Remote)),
                AiPolicy::Denied(AiDenial::FeatureDisabled)
            );
        }
    }

    #[test]
    fn settings_persist_and_are_scoped_to_account_and_feature() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("mail.db");
        let work = account("work");
        let personal = account("personal");
        let enabled = AiFeatureSettings {
            enabled: true,
            harness_override: Some("goose".into()),
        };
        {
            let store = Store::open(&db).unwrap();
            assert!(matches!(
                store.set_ai_feature_settings(&work.id, AiFeature::Ask, &enabled),
                Err(Error::UnknownAccount(_))
            ));
            store.upsert_account(&work).unwrap();
            store.testing_seed_legacy_account(&personal).unwrap();
            store
                .set_ai_feature_settings(&work.id, AiFeature::Ask, &enabled)
                .unwrap();
            let invalid = AiFeatureSettings {
                enabled: false,
                harness_override: Some("https://example.test/agent".into()),
            };
            assert!(matches!(
                store.set_ai_feature_settings(&work.id, AiFeature::Ask, &invalid),
                Err(Error::Invalid(_))
            ));
        }
        let store = Store::open(&db).unwrap();
        assert_eq!(
            store.ai_feature_settings(&work.id, AiFeature::Ask).unwrap(),
            enabled
        );
        for (account, feature) in [
            (&work.id, AiFeature::Summary),
            (&personal.id, AiFeature::Ask),
        ] {
            assert_eq!(
                store.ai_feature_settings(account, feature).unwrap(),
                AiFeatureSettings::default()
            );
        }
    }

    #[test]
    fn policy_uses_panel_selection_or_the_explicit_override() {
        let mut settings = AiFeatureSettings {
            enabled: true,
            harness_override: None,
        };
        let locality = |id: &str| match id {
            "codex" => Some(Locality::Remote),
            "goose" => Some(Locality::Local),
            _ => None,
        };
        assert_eq!(
            settings.policy(None, locality),
            AiPolicy::Denied(AiDenial::NoHarness)
        );
        assert_eq!(
            settings.policy(Some("codex"), locality),
            AiPolicy::Allowed {
                harness_id: "codex".into(),
                locality: Locality::Remote
            }
        );
        settings.harness_override = Some("goose".into());
        assert_eq!(
            settings.policy(Some("codex"), locality),
            AiPolicy::Allowed {
                harness_id: "goose".into(),
                locality: Locality::Local
            }
        );
        settings.harness_override = Some("missing".into());
        assert_eq!(
            settings.policy(Some("codex"), locality),
            AiPolicy::Denied(AiDenial::UnknownHarness)
        );
    }
}
