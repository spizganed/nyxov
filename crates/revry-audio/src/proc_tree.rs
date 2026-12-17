//! Picks the process trees to capture on Windows. Pure, so it runs in
//! tests on any OS.
//!
//! Process loopback can only capture a whole process tree (there is no
//! "this process only" mode), so a capture of a process also records all
//! its descendants.

use std::collections::{HashMap, HashSet};

use crate::rules::Track;

/// Picks the candidates (pid, track, payload) to capture:
/// - a blocker (an excluded app, a Revry process) and its ancestors are
///   never captured, so a blocker never leaks through an ancestor's tree,
/// - a `skip` pid (e.g. explorer.exe) is never captured,
/// - a candidate with a descendant candidate on another track is dropped,
///   so a game launched from Steam gets its own track, not Steam's,
/// - a candidate with a kept ancestor is dropped, as its audio is already
///   in that ancestor's capture on the same track.
///
/// The result only depends on the current snapshot, so the same processes
/// always give the same streams.
pub(crate) fn select_roots<N>(
    candidates: Vec<(u32, Track, N)>,
    blockers: &[u32],
    skip: &HashSet<u32>,
    parents: &HashMap<u32, u32>,
) -> Vec<(u32, Track, N)> {
    let blocked: HashSet<u32> = blockers
        .iter()
        .flat_map(|&pid| std::iter::once(pid).chain(ancestors(pid, parents)))
        .chain(skip.iter().copied())
        .collect();
    let viable: Vec<_> = candidates
        .into_iter()
        .filter(|(pid, _, _)| !blocked.contains(pid))
        .collect();
    let tracks: HashMap<u32, &Track> = viable.iter().map(|(p, t, _)| (*p, t)).collect();
    let tracks = &tracks;
    let split: HashSet<u32> = viable
        .iter()
        .flat_map(|(pid, track, _)| {
            ancestors(*pid, parents).filter(move |a| tracks.get(a).is_some_and(|t| *t != track))
        })
        .collect();
    let kept: Vec<_> = viable
        .into_iter()
        .filter(|(pid, _, _)| !split.contains(pid))
        .collect();
    let kept_pids: HashSet<u32> = kept.iter().map(|(pid, _, _)| *pid).collect();
    kept.into_iter()
        .filter(|(pid, _, _)| !ancestors(*pid, parents).any(|a| kept_pids.contains(&a)))
        .collect()
}

/// The farthest ancestor of `pid` reached through ancestors that all pass
/// `keep`, or `pid` itself. Gives the root of Revry's own process tree
/// (the UI that started the daemon) to leave out of the Desktop track.
pub(crate) fn outermost(pid: u32, parents: &HashMap<u32, u32>, keep: impl Fn(u32) -> bool) -> u32 {
    ancestors(pid, parents)
        .take_while(|&a| keep(a))
        .last()
        .unwrap_or(pid)
}

/// The ancestors of `pid`, nearest first (at most 64). `parents` holds every
/// running process, so the walk stops at a parent that has exited: its pid
/// may already belong to another process. It also stops at a loop back to
/// `pid`.
fn ancestors(pid: u32, parents: &HashMap<u32, u32>) -> impl Iterator<Item = u32> + '_ {
    let mut cur = pid;
    std::iter::from_fn(move || {
        let parent = *parents.get(&cur)?;
        // Stale parent pids (pid reuse) can form a loop.
        if parent == 0 || parent == cur || parent == pid || !parents.contains_key(&parent) {
            return None;
        }
        cur = parent;
        Some(parent)
    })
    .take(64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parents(edges: &[(u32, u32)]) -> HashMap<u32, u32> {
        edges.iter().copied().collect()
    }

    fn cand(pid: u32, app: &str) -> (u32, Track, ()) {
        (pid, Track::App(app.into()), ())
    }

    fn run(
        cands: &[(u32, &str)],
        blockers: &[u32],
        skip: &[u32],
        edges: &[(u32, u32)],
    ) -> Vec<u32> {
        let cands = cands.iter().map(|&(p, a)| cand(p, a)).collect();
        let skip = skip.iter().copied().collect();
        let mut out: Vec<u32> = select_roots(cands, blockers, &skip, &parents(edges))
            .into_iter()
            .map(|(pid, _, _)| pid)
            .collect();
        out.sort();
        out
    }

    #[test]
    fn launcher_yields_to_the_game_it_launched() {
        // Steam (10) launched a game (20) that launched a helper (30).
        let edges = [(10, 1), (20, 10), (30, 20)];
        let out = run(
            &[(10, "Steam"), (20, "Game"), (30, "Game")],
            &[],
            &[],
            &edges,
        );
        assert_eq!(out, vec![20]);
    }

    #[test]
    fn launcher_keeps_its_own_helpers() {
        // Steam (10) has its web helper (15) and a game (20).
        let edges = [(10, 1), (15, 10), (20, 10)];
        let out = run(
            &[(10, "Steam"), (15, "Steam"), (20, "Game")],
            &[],
            &[],
            &edges,
        );
        assert_eq!(out, vec![15, 20]);
    }

    #[test]
    fn same_track_child_folds_into_parent() {
        let edges = [(10, 1), (20, 10)];
        assert_eq!(run(&[(10, "A"), (20, "A")], &[], &[], &edges), vec![10]);
    }

    #[test]
    fn deepest_other_track_wins_over_all_ancestors() {
        // A (10) -> B (20) -> A (30): 30 is in both trees.
        let edges = [(10, 1), (20, 10), (30, 20)];
        assert_eq!(
            run(&[(10, "A"), (20, "B"), (30, "A")], &[], &[], &edges),
            vec![30]
        );
    }

    #[test]
    fn excluded_child_blocks_its_ancestors() {
        // Parent 10 has an excluded child 20 and a routed child 30.
        let edges = [(10, 1), (20, 10), (30, 10)];
        assert_eq!(
            run(&[(10, "Launcher"), (30, "Game")], &[20], &[], &edges),
            vec![30]
        );
    }

    #[test]
    fn revry_process_blocks_itself_and_its_ancestors() {
        // Terminal (10) runs revry (20); a game (30) runs beside it.
        let edges = [(10, 1), (20, 10), (30, 1)];
        let out = run(
            &[(10, "Terminal"), (20, "Revry"), (30, "Game")],
            &[20],
            &[],
            &edges,
        );
        assert_eq!(out, vec![30]);
    }

    #[test]
    fn explorer_is_never_a_root() {
        // Explorer (10) has a session and launched apps 20 and 30.
        let edges = [(10, 1), (20, 10), (30, 10)];
        let out = run(&[(10, "Explorer"), (20, "A")], &[], &[10], &edges);
        assert_eq!(out, vec![20]);
    }

    #[test]
    fn unrelated_apps_are_kept() {
        let edges = [(10, 1), (20, 1)];
        assert_eq!(run(&[(10, "A"), (20, "B")], &[], &[], &edges), vec![10, 20]);
    }

    #[test]
    fn parent_loop_terminates() {
        let edges = [(10, 20), (20, 10)];
        assert_eq!(
            run(&[(10, "A"), (20, "B")], &[], &[], &edges),
            Vec::<u32>::new()
        );
        assert_eq!(run(&[(10, "A")], &[], &[], &edges), vec![10]);
    }

    #[test]
    fn outermost_climbs_only_through_kept_ancestors() {
        // Explorer (1) -> revry-ui (10) -> revry-daemon (20).
        let p = parents(&[(20, 10), (10, 1), (1, 0)]);
        assert_eq!(outermost(20, &p, |pid| pid == 10), 10);
        assert_eq!(outermost(20, &p, |_| false), 20);
    }

    #[test]
    fn the_walk_stops_at_a_parent_that_has_exited() {
        // 10's parent 5 has exited: 5 is no running process, so it is no
        // ancestor even if a new process later gets pid 5.
        let p = parents(&[(10, 5), (20, 1), (1, 0)]);
        assert_eq!(ancestors(10, &p).count(), 0);
        assert_eq!(ancestors(20, &p).collect::<Vec<_>>(), vec![1]);
    }
}
