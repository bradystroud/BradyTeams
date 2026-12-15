use agents::{AgentSettings, SETTINGS_KEY};
use store::Store;

use super::runs::AgentRun;

const RUNS_KEY: &str = "agents.runs";
pub const RUNS_HISTORY_LIMIT: usize = 50;

/// Start of the name of an agent's API key among the database's secrets (`Store::secret`).
const API_KEY_SECRET_PREFIX: &str = "agent.";
const API_KEY_SECRET_SUFFIX: &str = ".api_key";

fn api_key_secret(agent_id: &str) -> String {
    format!("{API_KEY_SECRET_PREFIX}{agent_id}{API_KEY_SECRET_SUFFIX}")
}

/// The settings with every agent's API key. The keys are in the OS keyring; one that is still
/// in the settings JSON moves there now and leaves the JSON only after the keyring has it.
pub fn load_settings(store: &Store) -> AgentSettings {
    let mut settings = store
        .meta(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|json| AgentSettings::from_json(&json).ok())
        .unwrap_or_default();
    let mut key_in_json = false;
    for agent in &mut settings.agents {
        let secret = api_key_secret(&agent.id);
        let Some(key) = agent.backend.api_key_mut() else {
            continue;
        };
        if key.is_empty() {
            *key = store.secret(&secret).ok().flatten().unwrap_or_default();
        } else {
            key_in_json = true;
        }
    }
    if key_in_json {
        save_settings(store, &settings);
    }
    settings
}

/// Saves the settings, the API keys to the OS keyring. Without a keyring a key stays in the
/// settings JSON, so that the agent keeps working there.
pub fn save_settings(store: &Store, settings: &AgentSettings) {
    let mut stored = settings.clone();
    let mut kept = std::collections::BTreeSet::new();
    for agent in &mut stored.agents {
        let secret = api_key_secret(&agent.id);
        let Some(key) = agent.backend.api_key_mut() else {
            continue;
        };
        // An empty key is not a cleared one: the settings form cannot clear a key, and a key
        // the keyring could not give at load is empty here too. Its secret stays.
        kept.insert(secret.clone());
        if key.is_empty() {
            continue;
        }
        match store.set_secret(&secret, key) {
            Ok(()) => key.clear(),
            Err(error) => log::warn!("an agent API key stays in the private database: {error}"),
        }
    }
    // The key of an agent that was removed, or that no longer takes a key, goes too.
    for secret in store.secret_names().unwrap_or_default() {
        let api_key =
            secret.starts_with(API_KEY_SECRET_PREFIX) && secret.ends_with(API_KEY_SECRET_SUFFIX);
        if api_key && !kept.contains(&secret) {
            let _ = store.delete_secret(&secret);
        }
    }
    let _ = store.set_meta(SETTINGS_KEY, &stored.to_json());
}

pub fn load_runs(store: &Store) -> Vec<AgentRun> {
    store
        .meta(RUNS_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_runs(store: &Store, runs: &[AgentRun]) {
    let finished = runs.iter().filter(|run| run.is_finished()).count();
    let mut skipped = finished.saturating_sub(RUNS_HISTORY_LIMIT);
    let kept: Vec<&AgentRun> = runs
        .iter()
        .filter(|run| {
            if skipped > 0 && run.is_finished() {
                skipped -= 1;
                return false;
            }
            true
        })
        .collect();
    if let Ok(json) = serde_json::to_string(&kept) {
        let _ = store.set_meta(RUNS_KEY, &json);
    }
}

#[cfg(test)]
mod tests {
    use agents::AgentAction;

    use super::*;
    use crate::agents::fixtures::finished_run;

    #[test]
    fn settings_round_trip_and_default_when_missing() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load_settings(&store), AgentSettings::default());
        let mut settings = AgentSettings::default();
        settings.actions.push(AgentAction::build_this("copilot"));
        settings.actions[0].label = "Ask".to_owned();
        save_settings(&store, &settings);
        assert_eq!(load_settings(&store), settings);
    }

    fn with_key(key: &str) -> AgentSettings {
        let mut agent = agents::AgentProfile::anthropic();
        *agent.backend.api_key_mut().unwrap() = key.to_owned();
        AgentSettings {
            agents: vec![agents::AgentProfile::default(), agent],
            ..AgentSettings::default()
        }
    }

    fn stored_json(store: &Store) -> String {
        store.meta(SETTINGS_KEY).unwrap().unwrap()
    }

    #[test]
    fn an_api_key_is_saved_to_the_keyring_and_not_into_the_settings_json() {
        let store = Store::open_in_memory().unwrap();
        let settings = with_key("sk-demo-not-a-real-key");
        save_settings(&store, &settings);
        assert!(!stored_json(&store).contains("sk-demo-not-a-real-key"));
        assert_eq!(
            store.secret("agent.anthropic.api_key").unwrap().as_deref(),
            Some("sk-demo-not-a-real-key")
        );
        assert_eq!(load_settings(&store), settings);
    }

    #[test]
    fn a_key_in_older_settings_json_moves_to_the_keyring_on_load() {
        let store = Store::open_in_memory().unwrap();
        let settings = with_key("sk-demo-not-a-real-key");
        store.set_meta(SETTINGS_KEY, &settings.to_json()).unwrap();
        assert_eq!(load_settings(&store), settings);
        assert!(!stored_json(&store).contains("sk-demo-not-a-real-key"));
        assert_eq!(load_settings(&store), settings);
    }

    #[test]
    fn without_a_keyring_the_key_stays_in_the_settings_json() {
        let store = Store::open_in_memory_without_keyring().unwrap();
        let settings = with_key("sk-demo-not-a-real-key");
        save_settings(&store, &settings);
        assert!(stored_json(&store).contains("sk-demo-not-a-real-key"));
        assert_eq!(load_settings(&store), settings);
    }

    #[test]
    fn the_key_of_a_removed_agent_leaves_the_keyring_an_empty_key_does_not() {
        let store = Store::open_in_memory().unwrap();
        save_settings(&store, &with_key("sk-demo-not-a-real-key"));
        // What the settings look like after a load where the keyring did not answer.
        save_settings(&store, &with_key(""));
        assert_eq!(
            store.secret("agent.anthropic.api_key").unwrap().as_deref(),
            Some("sk-demo-not-a-real-key")
        );
        save_settings(&store, &AgentSettings::default());
        assert!(store.secret_names().unwrap().is_empty());
        // A secret that is not an API key is not this module's to remove.
        store.set_secret("mcp.token", "token").unwrap();
        save_settings(&store, &AgentSettings::default());
        assert_eq!(store.secret("mcp.token").unwrap().as_deref(), Some("token"));
    }

    #[test]
    fn broken_settings_json_falls_back_to_defaults() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(SETTINGS_KEY, "{not json").unwrap();
        assert_eq!(load_settings(&store), AgentSettings::default());
    }

    #[test]
    fn runs_round_trip_and_keep_the_last_fifty_finished() {
        let store = Store::open_in_memory().unwrap();
        assert!(load_runs(&store).is_empty());
        let runs: Vec<AgentRun> = (0..60).map(finished_run).collect();
        save_runs(&store, &runs);
        let loaded = load_runs(&store);
        assert_eq!(loaded.len(), RUNS_HISTORY_LIMIT);
        assert_eq!(loaded[0].id, 10);
        assert_eq!(loaded[49], runs[59]);
    }

    #[test]
    fn running_runs_are_persisted_and_load_as_interrupted() {
        let store = Store::open_in_memory().unwrap();
        let mut running = finished_run(1);
        running.state = crate::agents::runs::RunState::Running;
        running.ended_at = None;
        save_runs(&store, &[running, finished_run(2)]);
        let stored = load_runs(&store);
        assert_eq!(stored.len(), 2);
        assert!(stored[0].is_running());
    }
}
