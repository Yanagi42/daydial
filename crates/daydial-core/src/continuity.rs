//! Pure, zero-allocation cross-tool focus continuity state machine (`daydial-core`).
//!
//! Single source of truth unifying:
//! 1. Context-switch & interruption scanning (`scan_transitions_generic`),
//! 2. Deep Focus Block detection & clean-state sub-window trimming (`scan_deep_focus_blocks_generic`),
//! 3. Live daemon focus streak & `<60s` lock-screen group restoration (`project_live_focus`),
//! 4. Today `0m` near-miss Deep Focus diagnostics (`diagnose_near_deep_generic`).
//!
//! Hard architectural boundary: `FocusGroup` NEVER mutates `is_distraction` and NEVER rescues
//! distracting, `PassiveMedia`, or `Meeting` segments (`credited_deep => Active && !is_distraction`).

use crate::model::{
    ActivitySegment, Category, CollectorConfig, FocusFailure, FocusRole, GroupMembership,
    NearDeepStretch, SegmentState,
};
use crate::rules::{is_browser_exe_ci, SegmentClassification};

/// Built-in zero-config dev/docs/AI capabilities folded into the unified continuity kernel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BaselineCapabilities {
    pub neutral_companion: bool,
    pub tool_hop: bool,
}

/// How an individual segment contributes to an ongoing or newly started focus run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contribution {
    /// Core focus work: can independently start a focus run and counts toward both `focus_secs`
    /// and the `>= 50%` `core_secs` share.
    Core,
    /// Companion work: sustains an already-running focus run (`focus_secs`), never starts a run
    /// on its own, and does not count toward `core_secs`.
    Companion,
    /// Active non-focus work (distraction, `PassiveMedia`, `Meeting`, or unmatched `Neutral`):
    /// charges the single-bucket grace budget when a run is open.
    Detour,
    /// Away (`Idle` / `Locked` / `Sleep`): charges both `away_grace` (`<= min(60, grace)`) and `grace`.
    Away,
}

/// Transition classification between two consecutive counted-active segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    Initial,
    SameContext,
    GroupHop,
    IntraProjectHop,
    ContextSwitch { is_interruption: bool },
}

/// Semantic continuity signature compared by `daydial-collector` (`same_as_active`) so switching
/// browser tabs (with `enable_browser_uia == false`) or windows across `FocusGroup` / distraction /
/// role boundaries splits cleanly at `t_switch` instead of overwriting titles in place, while
/// keeping ordinary untagged browser tabs coalesced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContinuitySignature {
    pub groups: GroupMembership,
    pub category: Category,
    pub role: FocusRole,
    pub distraction: bool,
    pub neutral_companion: bool,
    pub tool_hop: bool,
}

impl ContinuitySignature {
    #[inline]
    pub fn of(seg: &ActivitySegment, cls: &SegmentClassification) -> Self {
        let base = crate::analytics::baseline_capabilities(seg);
        Self {
            groups: cls.groups,
            category: cls.category,
            role: cls.focus_role,
            distraction: cls.is_distraction,
            neutral_companion: base.neutral_companion,
            tool_hop: base.tool_hop,
        }
    }
}

/// Live focus streak & active `FocusGroup` bitmask projected from `LiveMetricsTracker` for
/// `CollectorEngine` (restoring active group continuity across `<60s` brief lock screens).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveFocusProjection {
    pub run_start_unix: Option<i64>,
    pub group_mask: u32,
    pub currently_eligible: bool,
}

/// Aggregated transition counters produced by [`scan_transitions_generic`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransitionTotals {
    pub context_switches: u32,
    pub focus_interruptions: u32,
    pub intra_project_hops: u32,
    pub avg_focus_span_secs: u32,
}

/// Zero-allocation read-only segment view shared across offline analytics and `LiveMetricsTracker`.
pub trait ContinuitySeg<'a>: Copy {
    fn start_ts(self) -> i64;
    fn end_ts(self) -> i64;
    fn dur(self) -> u32;
    fn state(self) -> SegmentState;
    fn category(self) -> Category;
    fn category_id(self) -> &'a str;
    fn focus_role(self) -> FocusRole;
    fn project(self) -> Option<&'a str>;
    fn app(self) -> &'a str;
    fn browser_domain(self) -> Option<&'a str>;
    fn is_distraction(self) -> bool;
    fn baseline(self) -> BaselineCapabilities;
    fn groups(self) -> GroupMembership;

    #[inline]
    fn is_counted_active(self) -> bool {
        self.state().is_counted_active()
    }

    /// True if this segment can independently start a focus run (and thus contribute to
    /// `potential_core_secs` during slow-path sub-window trimming).
    #[inline]
    fn is_potential_core(self) -> bool {
        self.state() == SegmentState::Active
            && !self.is_distraction()
            && self.focus_role() == FocusRole::Deep
    }
}

#[inline]
pub(crate) fn eq_opt_ci(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        (None, None) => true,
        _ => false,
    }
}

#[inline]
pub(crate) fn projects_conflict(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(x), Some(y)) if !x.eq_ignore_ascii_case(y))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepKind {
    GroupHit,
    UngroupedToolHop,
    StartedOrReanchored { workflow_boundary: bool },
    BaselineCompanion,
    Detour,
}

/// Pure `Copy` running focus state (`running`, active group intersection mask `G`,
/// and `anchor_project`).
#[derive(Debug, Clone, Copy, Default)]
pub struct FocusRunState<'a> {
    pub running: bool,
    pub group_mask: u32,
    pub anchor_project: Option<&'a str>,
}

impl<'a> FocusRunState<'a> {
    #[inline]
    pub const fn new() -> Self {
        Self {
            running: false,
            group_mask: 0,
            anchor_project: None,
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Evaluate one counted-active segment and advance masks when it contributes (`Core` or `Companion`).
    /// When returning `Contribution::Detour`, masks are kept intact so the caller can apply the
    /// single-bucket grace budget and call `reset()` only if grace expires.
    #[inline]
    fn step_active<S: ContinuitySeg<'a>>(&mut self, curr: S) -> (Contribution, StepKind) {
        let role = curr.focus_role();
        if curr.state() != SegmentState::Active
            || curr.is_distraction()
            || role == FocusRole::Distraction
        {
            return (Contribution::Detour, StepKind::Detour);
        }

        let m = curr.groups().members;
        let proj = curr.project();
        let base = curr.baseline();
        let same_proj =
            matches!((self.anchor_project, proj), (Some(x), Some(y)) if x.eq_ignore_ascii_case(y));
        let proj_conflict = projects_conflict(self.anchor_project, proj);

        // 1. Explicit project conflict (`proj A` -> `proj B`) is never silently masked by a group.
        if self.running && proj_conflict {
            if role == FocusRole::Deep {
                self.group_mask = m;
                self.anchor_project = proj;
                return (
                    Contribution::Core,
                    StepKind::StartedOrReanchored {
                        workflow_boundary: true,
                    },
                );
            }
            return (Contribution::Detour, StepKind::Detour);
        }

        // 2. Active FocusGroup monotonic intersection (`K = G & M`):
        //    category `FocusRole` remains the single source of truth (`Deep` -> Core, `Neutral` -> Companion).
        if self.running && (self.group_mask & m) != 0 {
            self.group_mask &= m;
            if role == FocusRole::Deep {
                if proj.is_some() {
                    self.anchor_project = proj;
                }
                return (Contribution::Core, StepKind::GroupHit);
            }
            if self.anchor_project.is_none() && proj.is_some() {
                self.anchor_project = proj;
            }
            return (Contribution::Companion, StepKind::GroupHit);
        }

        // 3. Same-project `Deep` hop or ungrouped built-in dev tool hop:
        //    preserves `group_mask` cleanly without category-specific hidden backdoors.
        if self.running
            && role == FocusRole::Deep
            && (same_proj || (m == 0 && self.group_mask == 0 && base.tool_hop))
        {
            if proj.is_some() {
                self.anchor_project = proj;
            }
            return (Contribution::Core, StepKind::UngroupedToolHop);
        }

        // 4. Start new focus run or re-anchor across disjoint workflows (`Deep` only).
        if role == FocusRole::Deep {
            let workflow_boundary = self.running && self.group_mask != 0 && !same_proj;
            let was_running = self.running;
            self.running = true;
            self.group_mask = m;
            if !was_running || workflow_boundary || proj.is_some() {
                self.anchor_project = proj;
            }
            return (
                Contribution::Core,
                StepKind::StartedOrReanchored { workflow_boundary },
            );
        }

        // 5. Same-project or built-in docs/AI `Neutral` companion fallback (preserves `group_mask`).
        if self.running && role == FocusRole::Neutral && (same_proj || base.neutral_companion) {
            if self.anchor_project.is_none() && proj.is_some() {
                self.anchor_project = proj;
            }
            return (Contribution::Companion, StepKind::BaselineCompanion);
        }

        // 6. Unmatched active segment -> Detour.
        (Contribution::Detour, StepKind::Detour)
    }
}

#[inline]
fn is_same_context<'a, S: ContinuitySeg<'a>>(prev: S, curr: S) -> bool {
    let same_browser_site = !is_browser_exe_ci(prev.app())
        || eq_opt_ci(prev.browser_domain(), curr.browser_domain());
    prev.app().eq_ignore_ascii_case(curr.app())
        && eq_opt_ci(prev.project(), curr.project())
        && prev.category() == curr.category()
        && prev.category_id() == curr.category_id()
        && prev.state() == curr.state()
        && prev.is_distraction() == curr.is_distraction()
        && prev.baseline().neutral_companion == curr.baseline().neutral_companion
        && prev.groups() == curr.groups()
        && same_browser_site
}

/// Shared transition, interruption, and average-focus-span scanner used identically by
/// `analyze_day` and `LiveMetricsTracker` (zero heap allocations).
pub fn scan_transitions_generic<'a, S, G, F>(
    n: usize,
    get: G,
    cfg: &CollectorConfig,
    mut on_switch: F,
) -> TransitionTotals
where
    S: ContinuitySeg<'a>,
    G: Fn(usize) -> S,
    F: FnMut(usize, usize, bool),
{
    let grace_limit = cfg.deep_focus_grace_secs;
    let away_grace = 60u32.min(grace_limit);

    let mut totals = TransitionTotals::default();
    let mut focus_runs_sum: u64 = 0;
    let mut focus_runs_count: u64 = 0;
    let mut current_focus_run_secs: u32 = 0;
    let mut pending_grace_secs: u32 = 0;
    let mut pending_away_or_gap_secs: u32 = 0;
    let mut prev_active: Option<(usize, S, bool)> = None;
    let mut last_seg_end_ts: Option<i64> = None;
    let mut state = FocusRunState::new();

    macro_rules! close_focus_run {
        () => {
            if current_focus_run_secs > 0 {
                focus_runs_sum += u64::from(current_focus_run_secs);
                focus_runs_count += 1;
                current_focus_run_secs = 0;
            }
            pending_grace_secs = 0;
            pending_away_or_gap_secs = 0;
            state.reset();
        };
    }

    for idx in 0..n {
        let item = get(idx);

        if let Some(last_end) = last_seg_end_ts {
            let gap = item.start_ts().saturating_sub(last_end);
            if gap > 0 {
                let gap_u32 = gap.min(i64::from(u32::MAX)) as u32;
                let next_away = pending_away_or_gap_secs.saturating_add(gap_u32);
                let next_grace = pending_grace_secs.saturating_add(gap_u32);
                if next_away > away_grace || next_grace > grace_limit {
                    close_focus_run!();
                    prev_active = None;
                } else if state.running {
                    pending_away_or_gap_secs = next_away;
                    pending_grace_secs = next_grace;
                }
            }
        }
        last_seg_end_ts = Some(item.end_ts());

        if !item.is_counted_active() {
            let next_away = pending_away_or_gap_secs.saturating_add(item.dur());
            let next_grace = pending_grace_secs.saturating_add(item.dur());
            if state.running && next_away <= away_grace && next_grace <= grace_limit {
                pending_away_or_gap_secs = next_away;
                pending_grace_secs = next_grace;
            } else {
                close_focus_run!();
                prev_active = None;
            }
            continue;
        }

        let was_running = state.running;
        let anchor_before = state.anchor_project;
        let in_grace_before = was_running && pending_grace_secs > 0;

        let (contrib, step_kind) = state.step_active(item);
        let curr_is_focus = matches!(contrib, Contribution::Core | Contribution::Companion);

        let transition = if let Some((_, prev, prev_was_focus)) = prev_active {
            if is_same_context(prev, item) {
                Transition::SameContext
            } else if prev_was_focus && curr_is_focus {
                match step_kind {
                    StepKind::StartedOrReanchored {
                        workflow_boundary: true,
                    } => Transition::ContextSwitch {
                        is_interruption: false,
                    },
                    StepKind::GroupHit => Transition::GroupHop,
                    StepKind::UngroupedToolHop | StepKind::BaselineCompanion => {
                        Transition::IntraProjectHop
                    }
                    StepKind::StartedOrReanchored {
                        workflow_boundary: false,
                    }
                    | StepKind::Detour => {
                        let same_explicit_proj = match (prev.project(), item.project()) {
                            (Some(p1), Some(p2)) => p1.eq_ignore_ascii_case(p2),
                            _ => false,
                        };
                        if same_explicit_proj
                            || (was_running
                                && !projects_conflict(anchor_before, item.project())
                                && prev.baseline().tool_hop
                                && contrib == Contribution::Core)
                        {
                            Transition::IntraProjectHop
                        } else {
                            Transition::ContextSwitch {
                                is_interruption: false,
                            }
                        }
                    }
                }
            } else {
                let is_interruption = item.is_distraction()
                    && (prev_was_focus
                        || (was_running && in_grace_before && !prev.is_distraction()));
                Transition::ContextSwitch { is_interruption }
            }
        } else {
            Transition::Initial
        };

        match transition {
            Transition::Initial | Transition::SameContext => {}
            Transition::GroupHop | Transition::IntraProjectHop => {
                totals.intra_project_hops += 1;
            }
            Transition::ContextSwitch { is_interruption } => {
                totals.context_switches += 1;
                if is_interruption {
                    totals.focus_interruptions += 1;
                }
                if let Some((prev_idx, _, _)) = prev_active {
                    on_switch(prev_idx, idx, is_interruption);
                }
            }
        }

        if curr_is_focus {
            current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur());
            pending_grace_secs = 0;
            pending_away_or_gap_secs = 0;
        } else if state.running {
            let next_grace = pending_grace_secs.saturating_add(item.dur());
            if next_grace <= grace_limit {
                pending_grace_secs = next_grace;
            } else {
                close_focus_run!();
            }
        }

        prev_active = Some((idx, item, curr_is_focus));
    }

    if current_focus_run_secs > 0 {
        focus_runs_sum += u64::from(current_focus_run_secs);
        focus_runs_count += 1;
    }
    if focus_runs_count > 0 {
        totals.avg_focus_span_secs = (focus_runs_sum / focus_runs_count) as u32;
    }
    totals
}

#[inline]
fn block_qualifies(focus_secs: u32, core_secs: u32, span_secs: u32, min_secs: u32) -> bool {
    focus_secs >= min_secs
        && span_secs > 0
        && u64::from(focus_secs) * 100 >= u64::from(span_secs) * 85
        && core_secs.saturating_mul(2) >= focus_secs
}

/// Replay `[l..=r]` from a clean empty state (`G = 0, anchor_project = None`)
/// invoking `on_seg(idx, Contribution)` for every segment in `[l..=r]`.
pub fn replay_subwindow_contributions<'a, S, G, F>(
    l: usize,
    r: usize,
    get: &G,
    cfg: &CollectorConfig,
    mut on_seg: F,
) where
    S: ContinuitySeg<'a>,
    G: Fn(usize) -> S,
    F: FnMut(usize, Contribution),
{
    if l > r {
        return;
    }
    let grace_secs = i64::from(cfg.deep_focus_grace_secs);
    let away_grace_secs = 60i64.min(grace_secs);
    let mut state = FocusRunState::new();
    let mut away_acc = 0i64;
    let mut non_focus_acc = 0i64;

    for idx in l..=r {
        let seg = get(idx);
        if idx > l {
            let gap = seg.start_ts().saturating_sub(get(idx - 1).end_ts());
            if gap > 0 {
                away_acc += gap;
                if away_acc > away_grace_secs || away_acc.saturating_add(non_focus_acc) > grace_secs
                {
                    state.reset();
                    away_acc = 0;
                    non_focus_acc = 0;
                }
            }
        }
        if !seg.is_counted_active() {
            away_acc += i64::from(seg.dur());
            if away_acc > away_grace_secs || away_acc.saturating_add(non_focus_acc) > grace_secs {
                state.reset();
                away_acc = 0;
                non_focus_acc = 0;
            }
            on_seg(idx, Contribution::Away);
            continue;
        }
        let (contrib, _) = state.step_active(seg);
        if matches!(contrib, Contribution::Core | Contribution::Companion) {
            away_acc = 0;
            non_focus_acc = 0;
        } else if state.running {
            non_focus_acc += i64::from(seg.dur());
            if away_acc.saturating_add(non_focus_acc) > grace_secs {
                state.reset();
                away_acc = 0;
                non_focus_acc = 0;
            }
        }
        on_seg(idx, contrib);
    }
}

/// Shared Deep Focus Block detector used identically by `analyze_day` and `LiveMetricsTracker`.
///
/// Uses `potential_core_secs` to gate slow-path sub-window trimming and replays every candidate
/// sub-window `[l..=r]` from a clean empty state (`G = 0, anchor_project = None`)
/// so earlier group masks never leak into or suppress downstream blocks.
pub fn scan_deep_focus_blocks_generic<'a, S, G, F>(
    n: usize,
    get: G,
    cfg: &CollectorConfig,
    mut on_block: F,
) where
    S: ContinuitySeg<'a>,
    G: Fn(usize) -> S,
    F: FnMut(usize, usize, u32, u32),
{
    let min_secs = cfg.deep_focus_min_secs.max(60);
    let grace_secs = i64::from(cfg.deep_focus_grace_secs);
    let away_grace_secs = 60i64.min(grace_secs);

    let mut i = 0usize;
    while i < n {
        let seg_i = get(i);
        if !seg_i.is_potential_core() {
            i += 1;
            continue;
        }

        let comp_start = i;
        let mut last_focus_idx = i;
        let mut state = FocusRunState::new();
        let (first_contrib, _) = state.step_active(seg_i);
        debug_assert_eq!(first_contrib, Contribution::Core);

        let mut comp_focus: u32 = seg_i.dur();
        let mut comp_core: u32 = seg_i.dur();
        let mut potential_core_secs: u32 = seg_i.dur();

        let mut j = i + 1;
        while j < n {
            let mut k = j;
            let mut non_focus_dur: i64 = 0;
            let mut away_or_gap_dur: i64 = 0;
            let mut bridged: Option<(usize, FocusRunState<'a>, Contribution)> = None;

            while k < n {
                let prev_end = get(k - 1).end_ts();
                let seg_k = get(k);
                let gap = seg_k.start_ts().saturating_sub(prev_end);
                if gap > 0 {
                    away_or_gap_dur += gap;
                }
                if away_or_gap_dur > away_grace_secs
                    || away_or_gap_dur.saturating_add(non_focus_dur) > grace_secs
                {
                    break;
                }
                if seg_k.is_counted_active() {
                    let mut probe_state = state;
                    let (contrib, _) = probe_state.step_active(seg_k);
                    if matches!(contrib, Contribution::Core | Contribution::Companion) {
                        bridged = Some((k, probe_state, contrib));
                        break;
                    }
                    non_focus_dur += i64::from(seg_k.dur());
                } else {
                    away_or_gap_dur += i64::from(seg_k.dur());
                }
                if away_or_gap_dur > away_grace_secs
                    || away_or_gap_dur.saturating_add(non_focus_dur) > grace_secs
                {
                    break;
                }
                k += 1;
            }

            if let Some((hit_k, next_state, contrib)) = bridged {
                for m_idx in j..hit_k {
                    let mid_seg = get(m_idx);
                    if mid_seg.is_potential_core() {
                        potential_core_secs = potential_core_secs.saturating_add(mid_seg.dur());
                    }
                }
                let hit_seg = get(hit_k);
                state = next_state;
                last_focus_idx = hit_k;
                comp_focus = comp_focus.saturating_add(hit_seg.dur());
                if contrib == Contribution::Core {
                    comp_core = comp_core.saturating_add(hit_seg.dur());
                }
                if hit_seg.is_potential_core() {
                    potential_core_secs = potential_core_secs.saturating_add(hit_seg.dur());
                }
                j = hit_k + 1;
            } else {
                break;
            }
        }

        let comp_span = get(last_focus_idx)
            .end_ts()
            .saturating_sub(get(comp_start).start_ts())
            .clamp(0, 86_400) as u32;

        if block_qualifies(comp_focus, comp_core, comp_span, min_secs) {
            on_block(comp_start, last_focus_idx, comp_focus, comp_span);
        } else if comp_focus >= min_secs && potential_core_secs.saturating_mul(2) >= min_secs {
            // Slow path: component failed whole-span density or core share (e.g. toxic prefix/tail
            // or a short leading anchor from another group downgrading a subsequent 25m+ group anchor).
            // Extract all non-overlapping maximal qualifying sub-windows via clean empty-state replay.
            let len = last_focus_idx - comp_start + 1;
            let mut pref_pot_focus = Vec::with_capacity(len + 1);
            let mut pref_pot_core = Vec::with_capacity(len + 1);
            let mut is_pot_core = Vec::with_capacity(len);
            pref_pot_focus.push(0u32);
            pref_pot_core.push(0u32);
            let mut acc_pf = 0u32;
            let mut acc_pc = 0u32;

            for offset in 0..len {
                let seg = get(comp_start + offset);
                let pot_c = seg.is_potential_core();
                let pot_f = seg.state() == SegmentState::Active
                    && !seg.is_distraction()
                    && seg.focus_role() != FocusRole::Distraction;
                if pot_f {
                    acc_pf = acc_pf.saturating_add(seg.dur());
                }
                if pot_c {
                    acc_pc = acc_pc.saturating_add(seg.dur());
                }
                is_pot_core.push(pot_c);
                pref_pot_focus.push(acc_pf);
                pref_pot_core.push(acc_pc);
            }

            let mut extracted: Vec<(usize, usize, u32, u32)> = Vec::new();
            let mut stack: Vec<(usize, usize)> = vec![(0, len - 1)];
            while let Some((lo, hi)) = stack.pop() {
                if lo > hi {
                    continue;
                }
                let avail_pf = pref_pot_focus[hi + 1] - pref_pot_focus[lo];
                let avail_pc = pref_pot_core[hi + 1] - pref_pot_core[lo];
                if avail_pf < min_secs || avail_pc.saturating_mul(2) < min_secs {
                    continue;
                }

                let mut best: Option<(usize, usize, u32, u32)> = None;
                for l in lo..=hi {
                    if !is_pot_core[l] {
                        continue;
                    }
                    let max_possible_f = pref_pot_focus[hi + 1] - pref_pot_focus[l];
                    if max_possible_f < min_secs {
                        break;
                    }
                    if let Some((_, _, bf, _)) = best {
                        if max_possible_f < bf {
                            break;
                        }
                    }

                    // Clean empty-state forward replay from `comp_start + l` across `l..=hi`.
                    let seg_l = get(comp_start + l);
                    let l_start = seg_l.start_ts();
                    let mut sub_state = FocusRunState::new();
                    let (c0, _) = sub_state.step_active(seg_l);
                    debug_assert_eq!(c0, Contribution::Core);

                    let mut sub_focus = seg_l.dur();
                    let mut sub_core = seg_l.dur();
                    let span0 = seg_l.end_ts().saturating_sub(l_start).clamp(0, 86_400) as u32;
                    if block_qualifies(sub_focus, sub_core, span0, min_secs) {
                        let better = match best {
                            None => true,
                            Some((_, _, bf, bspan)) => {
                                sub_focus > bf || (sub_focus == bf && span0 > bspan)
                            }
                        };
                        if better {
                            best = Some((l, l, sub_focus, span0));
                        }
                    }

                    let mut away_acc = 0i64;
                    let mut non_focus_acc = 0i64;
                    for r in (l + 1)..=hi {
                        let prev_end = get(comp_start + r - 1).end_ts();
                        let seg_r = get(comp_start + r);
                        let gap = seg_r.start_ts().saturating_sub(prev_end);
                        if gap > 0 {
                            away_acc += gap;
                        }
                        if away_acc > away_grace_secs
                            || away_acc.saturating_add(non_focus_acc) > grace_secs
                        {
                            break;
                        }
                        if !seg_r.is_counted_active() {
                            away_acc += i64::from(seg_r.dur());
                            if away_acc > away_grace_secs
                                || away_acc.saturating_add(non_focus_acc) > grace_secs
                            {
                                break;
                            }
                            continue;
                        }
                        let (contrib, _) = sub_state.step_active(seg_r);
                        if matches!(contrib, Contribution::Core | Contribution::Companion) {
                            away_acc = 0;
                            non_focus_acc = 0;
                            sub_focus = sub_focus.saturating_add(seg_r.dur());
                            if contrib == Contribution::Core {
                                sub_core = sub_core.saturating_add(seg_r.dur());
                            }
                            let span =
                                seg_r.end_ts().saturating_sub(l_start).clamp(0, 86_400) as u32;
                            if block_qualifies(sub_focus, sub_core, span, min_secs) {
                                let better = match best {
                                    None => true,
                                    Some((_, _, bf, bspan)) => {
                                        sub_focus > bf || (sub_focus == bf && span > bspan)
                                    }
                                };
                                if better {
                                    best = Some((l, r, sub_focus, span));
                                }
                            }
                        } else {
                            non_focus_acc += i64::from(seg_r.dur());
                            if away_acc.saturating_add(non_focus_acc) > grace_secs {
                                break;
                            }
                        }
                    }
                }

                if let Some((bl, br, bf, bspan)) = best {
                    extracted.push((comp_start + bl, comp_start + br, bf, bspan));
                    if br + 1 <= hi {
                        stack.push((br + 1, hi));
                    }
                    if bl > lo {
                        stack.push((lo, bl - 1));
                    }
                }
            }

            extracted.sort_unstable_by_key(|&(l, _, _, _)| l);
            for (bl, br, bf, bspan) in extracted {
                on_block(bl, br, bf, bspan);
            }
        }

        i = last_focus_idx + 1;
    }
}

/// Project live focus streak start, active `FocusGroup` bitmask, and immediate tail eligibility
/// across `committed` (`0..n_committed`) plus an optional live `tail_probe` (which may have `dur == 0`
/// right at a foreground window switch or unlock edge).
pub fn project_live_focus<'a, S, G>(
    n_committed: usize,
    get_committed: G,
    tail_probe: Option<S>,
    cfg: &CollectorConfig,
) -> LiveFocusProjection
where
    S: ContinuitySeg<'a>,
    G: Fn(usize) -> S,
{
    let grace_limit = cfg.deep_focus_grace_secs;
    let away_grace = 60u32.min(grace_limit);

    let mut state = FocusRunState::new();
    let mut run_start_unix: Option<i64> = None;
    let mut pending_grace_secs: u32 = 0;
    let mut pending_away_or_gap_secs: u32 = 0;
    let mut last_end_ts: Option<i64> = None;
    let mut last_eligible = false;

    let mut step_one = |seg: S| {
        if let Some(prev_end) = last_end_ts {
            let gap = seg.start_ts().saturating_sub(prev_end);
            if gap > 0 {
                let gap_u32 = gap.min(i64::from(u32::MAX)) as u32;
                let next_away = pending_away_or_gap_secs.saturating_add(gap_u32);
                let next_grace = pending_grace_secs.saturating_add(gap_u32);
                if next_away > away_grace || next_grace > grace_limit {
                    state.reset();
                    run_start_unix = None;
                    pending_grace_secs = 0;
                    pending_away_or_gap_secs = 0;
                    last_eligible = false;
                } else if state.running {
                    pending_away_or_gap_secs = next_away;
                    pending_grace_secs = next_grace;
                }
            }
        }
        last_end_ts = Some(seg.end_ts().max(seg.start_ts()));

        if !seg.is_counted_active() {
            let next_away = pending_away_or_gap_secs.saturating_add(seg.dur());
            let next_grace = pending_grace_secs.saturating_add(seg.dur());
            if state.running && next_away <= away_grace && next_grace <= grace_limit {
                pending_away_or_gap_secs = next_away;
                pending_grace_secs = next_grace;
            } else {
                state.reset();
                run_start_unix = None;
                pending_grace_secs = 0;
                pending_away_or_gap_secs = 0;
            }
            last_eligible = false;
            return;
        }

        let was_running = state.running;
        let (contrib, _) = state.step_active(seg);
        if matches!(contrib, Contribution::Core | Contribution::Companion) {
            if !was_running || run_start_unix.is_none() {
                run_start_unix = Some(seg.start_ts());
            }
            pending_grace_secs = 0;
            pending_away_or_gap_secs = 0;
            last_eligible = true;
        } else {
            last_eligible = false;
            if state.running {
                let next_grace = pending_grace_secs.saturating_add(seg.dur());
                if next_grace <= grace_limit {
                    pending_grace_secs = next_grace;
                } else {
                    state.reset();
                    run_start_unix = None;
                    pending_grace_secs = 0;
                    pending_away_or_gap_secs = 0;
                }
            }
        }
    };

    for idx in 0..n_committed {
        step_one(get_committed(idx));
    }
    if let Some(probe) = tail_probe {
        step_one(probe);
    } else {
        last_eligible = false;
    }

    LiveFocusProjection {
        run_start_unix: if state.running { run_start_unix } else { None },
        group_mask: if state.running { state.group_mask } else { 0 },
        currently_eligible: state.running && last_eligible,
    }
}

/// Derive a factual near-miss Deep Focus diagnostic when `deep_focus_secs == 0`,
/// using the exact same continuity state machine (including `FocusGroup`s and `BaselineCapabilities`)
/// rather than UI-side substring guessing.
pub fn diagnose_near_deep_generic<'a, S, G, Sods, Breaker>(
    n: usize,
    get: G,
    get_sods: Sods,
    get_breaker: Breaker,
    cfg: &CollectorConfig,
) -> Option<NearDeepStretch>
where
    S: ContinuitySeg<'a>,
    G: Fn(usize) -> S,
    Sods: Fn(usize) -> (u32, u32),
    Breaker: Fn(usize) -> (Option<String>, Option<String>),
{
    if n == 0 {
        return None;
    }
    let min_secs = cfg.deep_focus_min_secs.max(60);
    let grace_secs = i64::from(cfg.deep_focus_grace_secs);
    let away_grace_secs = 60i64.min(grace_secs);
    let away_grace_u32 = 60u32.min(cfg.deep_focus_grace_secs);

    let last_active_idx = (0..n).rev().find(|&idx| get(idx).is_counted_active());

    struct Candidate {
        comp_start: usize,
        last_focus_idx: usize,
        focus_secs: u32,
        core_secs: u32,
        span_secs: u32,
    }

    let mut best: Option<Candidate> = None;
    let mut i = 0usize;
    while i < n {
        let seg_i = get(i);
        if !seg_i.is_potential_core() {
            i += 1;
            continue;
        }
        let comp_start = i;
        let mut last_focus_idx = i;
        let mut state = FocusRunState::new();
        let _ = state.step_active(seg_i);
        let mut focus_secs = seg_i.dur();
        let mut core_secs = seg_i.dur();

        let mut j = i + 1;
        while j < n {
            let mut k = j;
            let mut non_focus_dur = 0i64;
            let mut away_or_gap_dur = 0i64;
            let mut bridged: Option<(usize, FocusRunState<'a>, Contribution)> = None;

            while k < n {
                let prev_end = get(k - 1).end_ts();
                let seg_k = get(k);
                let gap = seg_k.start_ts().saturating_sub(prev_end);
                if gap > 0 {
                    away_or_gap_dur += gap;
                }
                if away_or_gap_dur > away_grace_secs
                    || away_or_gap_dur.saturating_add(non_focus_dur) > grace_secs
                {
                    break;
                }
                if seg_k.is_counted_active() {
                    let mut probe_state = state;
                    let (contrib, _) = probe_state.step_active(seg_k);
                    if matches!(contrib, Contribution::Core | Contribution::Companion) {
                        bridged = Some((k, probe_state, contrib));
                        break;
                    }
                    non_focus_dur += i64::from(seg_k.dur());
                } else {
                    away_or_gap_dur += i64::from(seg_k.dur());
                }
                if away_or_gap_dur > away_grace_secs
                    || away_or_gap_dur.saturating_add(non_focus_dur) > grace_secs
                {
                    break;
                }
                k += 1;
            }

            if let Some((hit_k, next_state, contrib)) = bridged {
                let hit_seg = get(hit_k);
                state = next_state;
                last_focus_idx = hit_k;
                focus_secs = focus_secs.saturating_add(hit_seg.dur());
                if contrib == Contribution::Core {
                    core_secs = core_secs.saturating_add(hit_seg.dur());
                }
                j = hit_k + 1;
            } else {
                break;
            }
        }

        if focus_secs >= 60 && best.as_ref().is_none_or(|b| focus_secs > b.focus_secs) {
            let span_secs = get(last_focus_idx)
                .end_ts()
                .saturating_sub(get(comp_start).start_ts())
                .clamp(0, 86_400) as u32;
            best = Some(Candidate {
                comp_start,
                last_focus_idx,
                focus_secs,
                core_secs,
                span_secs,
            });
        }
        i = last_focus_idx + 1;
    }

    let cand = best?;
    let (start_sod, _) = get_sods(cand.comp_start);
    let (_, end_sod) = get_sods(cand.last_focus_idx);

    let failure = if cand.focus_secs >= min_secs {
        if cand.core_secs.saturating_mul(2) < cand.focus_secs {
            FocusFailure::InsufficientCore {
                core_secs: cand.core_secs,
            }
        } else {
            let density_pct = if cand.span_secs > 0 {
                ((u64::from(cand.focus_secs) * 100) / u64::from(cand.span_secs)).min(100) as u8
            } else {
                0
            };
            FocusFailure::LowDensity { density_pct }
        }
    } else if cand.last_focus_idx + 1 < n {
        let next_idx = cand.last_focus_idx + 1;
        let next = get(next_idx);
        let (next_s_sod, _) = get_sods(next_idx);
        let gap = next_s_sod.saturating_sub(end_sod);
        if gap > away_grace_u32 || !next.is_counted_active() {
            let mut away_dur = if !next.is_counted_active() {
                gap.saturating_add(next.dur())
            } else {
                gap
            };
            let mut m = next_idx + 1;
            while m < n && !get(m).is_counted_active() {
                away_dur = away_dur.saturating_add(get(m).dur());
                m += 1;
            }
            FocusFailure::GraceExpired {
                is_away: true,
                at_sod: end_sod,
                break_secs: away_dur.max(60),
                breaker_app_name: None,
                breaker_domain: None,
            }
        } else {
            let mut detour = next.dur();
            let mut m = next_idx + 1;
            while m < n && get(m).is_counted_active() && !get(m).is_potential_core() {
                detour = detour.saturating_add(get(m).dur());
                m += 1;
            }
            let (app_name, dom) = get_breaker(next_idx);
            FocusFailure::GraceExpired {
                is_away: false,
                at_sod: next_s_sod,
                break_secs: detour,
                breaker_app_name: app_name,
                breaker_domain: dom,
            }
        }
    } else {
        FocusFailure::BelowMinimum {
            in_progress_at_tail: Some(cand.last_focus_idx) == last_active_idx,
        }
    };

    Some(NearDeepStretch {
        start_sod,
        end_sod,
        focus_secs: cand.focus_secs,
        core_secs: cand.core_secs,
        span_secs: cand.span_secs,
        failure,
    })
}
