//! Startup diagnostics: is this configuration able to search?
//!
//! The same answer is used by `/readyz` and by `rustxng --check-config`, so the
//! HTTP endpoint and the CLI cannot drift apart.

use serde::Serialize;

use crate::engine::state::{CircuitState, EngineSnapshot};
use crate::settings::{SearchMode, Settings};

/// Outcome of evaluating a configuration without contacting any provider.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Readiness {
    pub settings_schema_version: u32,
    pub ready: bool,
    /// Number of engines the registry built from the configuration.
    pub engines: usize,
    /// Whether a local index is available.
    pub local_index: bool,
    /// Why the instance cannot search. Empty when `ready` is true.
    pub reasons: Vec<String>,
    /// Configured sources that are broken, whether or not others can answer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<String>,
    /// Live state of every configured engine, including ones that failed to
    /// initialise. Empty until [`Readiness::with_engine_snapshots`] runs.
    pub engine_status: Vec<EngineReadiness>,
}

/// Compact per-engine health for `/readyz`.
///
/// `/readyz` is public, so this omits request counters and failure ratios that
/// `/stats/errors` and `/metrics` already expose. `available` follows the same
/// rule as routing: not suspended or resting, and the circuit is not open.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EngineReadiness {
    pub engine: String,
    /// Whether the engine may be picked as a routing target right now.
    pub available: bool,
    pub suspended: bool,
    pub resting: bool,
    pub circuit: CircuitState,
}

impl EngineReadiness {
    /// Builds the public status from a `/stats` snapshot.
    pub fn from_snapshot(snapshot: &EngineSnapshot) -> Self {
        Self {
            engine: snapshot.engine.clone(),
            available: !snapshot.suspended
                && !snapshot.resting
                && snapshot.circuit != CircuitState::Open,
            suspended: snapshot.suspended,
            resting: snapshot.resting,
            circuit: snapshot.circuit,
        }
    }
}

impl Readiness {
    /// Checks whether configured search sources are usable without network I/O.
    pub fn evaluate(settings: &Settings, engines: usize, index_open: Option<bool>) -> Self {
        let configured = || {
            [
                settings.search.local_index_path.trim(),
                settings.search.wikipedia_index_path.trim(),
            ]
            .iter()
            .filter(|path| !path.is_empty())
            .any(|path| std::path::Path::new(path).join("meta.json").is_file())
        };
        let local_only = settings.search.default_mode() == SearchMode::LocalOnly;
        let local_index = index_open.unwrap_or_else(|| !local_only && configured());
        let ready = local_index
            || ((local_only || engines == 0) && settings.search.local_references)
            || (!local_only && engines > 0);
        let reasons = if ready {
            Vec::new()
        } else if local_only {
            vec!["no local index is available".to_string()]
        } else {
            vec![
                "no search engine is enabled".to_string(),
                "no local index is available".to_string(),
            ]
        };
        Self {
            settings_schema_version: settings.settings_schema_version,
            ready,
            engines,
            local_index,
            reasons,
            degraded: Vec::new(),
            engine_status: Vec::new(),
        }
    }

    /// Records configured indexes that exist on disk but did not open.
    ///
    /// A path nothing was built at is not a fault: the defaults name both.
    pub fn with_index_state(
        mut self,
        settings: &Settings,
        local_open: bool,
        wikipedia_open: bool,
    ) -> Self {
        for (name, path, open) in [
            ("local", &settings.search.local_index_path, local_open),
            (
                "wikipedia",
                &settings.search.wikipedia_index_path,
                wikipedia_open,
            ),
        ] {
            let path = path.trim();
            if !open && !path.is_empty() && std::path::Path::new(path).exists() {
                // `/readyz` is public, so the path itself stays out.
                self.degraded
                    .push(format!("the {name} index could not be opened"));
            }
        }
        self
    }

    /// Attaches the live per-engine state.
    ///
    /// Runtime unavailability does not change `ready` or the HTTP status:
    /// `/readyz` still answers whether a search source is configured, not
    /// whether every provider is reachable.
    pub fn with_engine_snapshots(mut self, snapshots: &[EngineSnapshot]) -> Self {
        self.engine_status = snapshots
            .iter()
            .map(EngineReadiness::from_snapshot)
            .collect();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::state::EngineSnapshot;

    fn expected(ready: bool, engines: usize) -> Readiness {
        Readiness {
            settings_schema_version: 1,
            ready,
            engines,
            local_index: false,
            reasons: Vec::new(),
            degraded: Vec::new(),
            engine_status: Vec::new(),
        }
    }

    #[test]
    fn an_engine_or_an_index_is_enough() {
        let mut settings = Settings::defaults();
        settings.search.local_index_path = String::new();
        settings.search.wikipedia_index_path = String::new();
        assert_eq!(Readiness::evaluate(&settings, 1, None), expected(true, 1));
        let empty = Readiness::evaluate(&settings, 0, None);
        assert!(!empty.ready);
        assert_eq!(empty.reasons.len(), 2);
        assert!(empty.engine_status.is_empty());
        settings.search.local_references = true;
        assert!(Readiness::evaluate(&settings, 0, Some(false)).ready);
    }

    #[test]
    fn only_an_existing_unopened_index_is_degraded() {
        let directory = tempfile::tempdir().unwrap();
        let mut settings = Settings::defaults();
        settings.search.local_index_path = directory.path().display().to_string();
        settings.search.wikipedia_index_path =
            directory.path().join("absent").display().to_string();
        let evaluate = |open| {
            Readiness::evaluate(&settings, 1, Some(open)).with_index_state(&settings, open, false)
        };
        assert_eq!(
            evaluate(false).degraded,
            ["the local index could not be opened"]
        );
        assert!(evaluate(false).ready, "an engine still answers");
        assert!(evaluate(true).degraded.is_empty());
    }

    #[test]
    fn local_only_requires_a_confirmed_open_index() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("meta.json"), "{}").unwrap();
        let mut settings = Settings::defaults();
        settings.search.local_index_path = directory.path().display().to_string();
        settings.search.mode = Some(SearchMode::LocalOnly);
        for index_open in [None, Some(false)] {
            let readiness = Readiness::evaluate(&settings, 2, index_open);
            assert!(!readiness.ready);
            assert!(!readiness.local_index);
            assert_eq!(readiness.reasons, ["no local index is available"]);
        }
        assert!(Readiness::evaluate(&settings, 0, Some(true)).ready);
        settings.search.local_references = true;
        let references = Readiness::evaluate(&settings, 0, Some(false));
        assert!(references.ready);
        assert!(!references.local_index);
    }

    #[test]
    fn engine_snapshots_report_availability_without_changing_ready() {
        let mut settings = Settings::defaults();
        settings.search.local_index_path = String::new();
        settings.search.wikipedia_index_path = String::new();
        let idle = EngineSnapshot::idle("alpha");
        let mut open = EngineSnapshot::idle("beta");
        open.circuit = CircuitState::Open;
        let resting = {
            let mut snapshot = EngineSnapshot::idle("gamma");
            snapshot.resting = true;
            snapshot
        };
        let failed = EngineSnapshot::unavailable("kaput", "missing api key");
        let half_open = {
            let mut snapshot = EngineSnapshot::idle("delta");
            snapshot.circuit = CircuitState::HalfOpen;
            snapshot
        };

        let readiness = Readiness::evaluate(&settings, 4, Some(false))
            .with_engine_snapshots(&[idle, open, resting, failed, half_open]);
        assert!(
            readiness.ready,
            "configured engines still make the instance ready"
        );
        assert_eq!(
            readiness.engine_status,
            [
                EngineReadiness {
                    engine: "alpha".into(),
                    available: true,
                    suspended: false,
                    resting: false,
                    circuit: CircuitState::Closed,
                },
                EngineReadiness {
                    engine: "beta".into(),
                    available: false,
                    suspended: false,
                    resting: false,
                    circuit: CircuitState::Open,
                },
                EngineReadiness {
                    engine: "gamma".into(),
                    available: false,
                    suspended: false,
                    resting: true,
                    circuit: CircuitState::Closed,
                },
                EngineReadiness {
                    engine: "kaput".into(),
                    available: false,
                    suspended: true,
                    resting: false,
                    circuit: CircuitState::Closed,
                },
                EngineReadiness {
                    engine: "delta".into(),
                    available: true,
                    suspended: false,
                    resting: false,
                    circuit: CircuitState::HalfOpen,
                },
            ]
        );
    }
}
