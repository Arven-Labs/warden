//! The hub's timer over the arca stores (P-25 of the arca): a `put` that dies half way leaves a `.tmp-<16 hex>` (an encrypted
//! object, no clear text) in its owner's `blob/` or `manifest/`, and nothing else removes it. The hub sweeps them when it starts and
//! then once a day, only the ones `ORPHAN_MIN_AGE` old (`arca_api::sweep_owner_stores`). The hub has no lock around a `put`: the
//! age is the only protection of one in flight.

use std::path::PathBuf;
use std::time::Duration;

use crate::arca_api::{sweep_owner_stores, ORPHAN_MIN_AGE};

/// How often the hub sweeps (not configurable, unlike the worktree sweep). A temporary is only removed after `ORPHAN_MIN_AGE` (a
/// day), so sweeping more often than the age buys nothing.
pub const DEFAULT_SWEEP: Duration = ORPHAN_MIN_AGE;

/// Sweeps now and then every `every`, forever (the caller aborts it). Unlike `worktree_sweep_loop` the first pass is at once: what
/// a hub that was down for days left behind is the thing to clear, and the stores are small folders. A missed tick waits, it does
/// not run twice in a row.
pub(crate) async fn arca_sweep_loop(dir: PathBuf, every: Duration) {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let removed = sweep_owner_stores(&dir, ORPHAN_MIN_AGE).await;
        if removed > 0 {
            tracing::info!(count = removed, "removed old temporary files left by interrupted uploads in the arca stores");
        }
    }
}
