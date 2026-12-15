use std::time::{Duration, Instant};

use gpui::SharedString;

use crate::{
    config::LspMemoryGuard,
    process_memory::{HostMemory, MemoryPressure},
};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::workspace) enum GuardLevel {
    #[default]
    Normal,
    Elevated,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum PauseReason {
    Idle,
    BackgroundMemory,
    MemoryGuard {
        reason: SharedString,
        peak_bytes: u64,
    },
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::workspace) struct DomainBudget {
    pub total_host_bytes: u64,
    pub available_host_bytes: u64,
    pub reserve_bytes: u64,
    pub budget_bytes: u64,
    pub used_lsp_bytes: u64,
    pub level: GuardLevel,
    pub ratio: f32,
}

impl DomainBudget {
    pub(super) fn fallback(
        used_lsp_bytes: u64,
        guard: LspMemoryGuard,
        limit_mb: Option<u64>,
    ) -> Self {
        let fallback_total = 16 * GIB;
        let host = HostMemory {
            total_bytes: fallback_total,
            available_bytes: fallback_total.saturating_sub(used_lsp_bytes),
            pressure: MemoryPressure::Normal,
        };
        compute_domain_budget(host, used_lsp_bytes, guard, limit_mb, GuardLevel::Normal)
    }
}

pub(super) fn idle_timeout(guard: LspMemoryGuard) -> Duration {
    match guard {
        LspMemoryGuard::Auto => Duration::from_secs(60),
        LspMemoryGuard::Compact => Duration::from_secs(30),
        LspMemoryGuard::Relaxed => Duration::from_secs(180),
    }
}

pub(super) fn compute_domain_budget(
    host: HostMemory,
    used_lsp_bytes: u64,
    guard: LspMemoryGuard,
    limit_mb: Option<u64>,
    previous_level: GuardLevel,
) -> DomainBudget {
    let total = host.total_bytes.max(512 * MIB);
    let available = host.available_bytes.min(total);

    let (reserve_pct, min_reserve, max_reserve, cap_pct) = match guard {
        LspMemoryGuard::Auto => (
            0.18_f64,
            if total <= 8 * GIB {
                1536 * MIB
            } else {
                2 * GIB
            },
            6 * GIB,
            0.35_f64,
        ),
        LspMemoryGuard::Compact => (0.25_f64, 2 * GIB, 8 * GIB, 0.20_f64),
        LspMemoryGuard::Relaxed => (0.12_f64, 1536 * MIB, 4 * GIB, 0.55_f64),
    };

    let reserve_bytes = ((total as f64 * reserve_pct) as u64)
        .clamp(min_reserve, max_reserve)
        .min(total / 2);

    let static_cap = limit_mb
        .map(|mb| mb.saturating_mul(MIB))
        .unwrap_or_else(|| (total as f64 * cap_pct) as u64);

    let dynamic_headroom = available
        .saturating_add(used_lsp_bytes)
        .saturating_sub(reserve_bytes);
    let budget_bytes = static_cap.min(dynamic_headroom);

    let ratio = if budget_bytes == 0 {
        if used_lsp_bytes > 0 { 1.0 } else { 0.0 }
    } else {
        (used_lsp_bytes as f64 / budget_bytes as f64) as f32
    };

    let elevated_enter = ratio >= 0.75
        || available < reserve_bytes.saturating_mul(3) / 2
        || host.pressure == MemoryPressure::Elevated;
    let elevated_stay = previous_level >= GuardLevel::Elevated
        && (ratio >= 0.65
            || available < reserve_bytes.saturating_mul(3) / 2
            || host.pressure != MemoryPressure::Normal);

    let level = if available < reserve_bytes
        || host.pressure == MemoryPressure::Critical
        || (budget_bytes == 0 && used_lsp_bytes > 0)
        || used_lsp_bytes > budget_bytes
    {
        GuardLevel::Critical
    } else if elevated_enter || elevated_stay {
        GuardLevel::Elevated
    } else {
        GuardLevel::Normal
    };

    DomainBudget {
        total_host_bytes: total,
        available_host_bytes: available,
        reserve_bytes,
        budget_bytes,
        used_lsp_bytes,
        level,
        ratio,
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ServerSample {
    pub id: usize,
    pub memory_bytes: u64,
    pub open_docs: usize,
    pub has_active_window: bool,
    pub is_active_tab: bool,
    pub newest_window_seq: u64,
    pub last_used: Instant,
    pub is_starting: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EvictionDecision {
    pub id: usize,
    pub reason: PauseReason,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct GuardPlan {
    pub evict: Vec<EvictionDecision>,
    pub projected_used_bytes: u64,
    pub projected_available_bytes: u64,
}

pub(super) fn evaluate_guard(
    budget: &DomainBudget,
    servers: &[ServerSample],
    now: Instant,
    guard: LspMemoryGuard,
) -> GuardPlan {
    let mut projected_used = budget.used_lsp_bytes;
    let mut projected_available = budget.available_host_bytes;
    let mut evicted = vec![false; servers.len()];
    let mut decisions = Vec::new();
    let timeout = idle_timeout(guard);

    // Phase 1: Reap idle zero-document servers regardless of pressure.
    for (idx, server) in servers.iter().enumerate() {
        if server.open_docs == 0
            && !server.is_starting
            && now.saturating_duration_since(server.last_used) >= timeout
        {
            evicted[idx] = true;
            projected_used = projected_used.saturating_sub(server.memory_bytes);
            projected_available = projected_available.saturating_add(server.memory_bytes);
            decisions.push(EvictionDecision {
                id: server.id,
                reason: PauseReason::Idle,
            });
        }
    }

    if budget.level == GuardLevel::Normal {
        return GuardPlan {
            evict: decisions,
            projected_used_bytes: projected_used,
            projected_available_bytes: projected_available,
        };
    }

    // Phase 2: Under Elevated/Critical pressure, reclaim down to 65% budget & 125% reserve.
    let target_used = (budget.budget_bytes as f64 * 0.65) as u64;
    let target_available = (budget.reserve_bytes as f64 * 1.25) as u64;

    loop {
        let need_reclaim = projected_used > target_used || projected_available < target_available;
        if !need_reclaim {
            break;
        }
        let still_critical = budget.level == GuardLevel::Critical
            && (projected_used > budget.budget_bytes || projected_available < budget.reserve_bytes);

        let next = servers
            .iter()
            .enumerate()
            .filter(|(idx, _)| !evicted[*idx])
            .filter_map(|(idx, server)| {
                let tier = if server.open_docs == 0 {
                    0_u8
                } else if !server.has_active_window {
                    1_u8
                } else if !server.is_active_tab {
                    2_u8
                } else if still_critical {
                    3_u8
                } else {
                    return None;
                };
                Some((idx, tier, server))
            })
            .min_by(|(_, tier_a, a), (_, tier_b, b)| {
                tier_a.cmp(tier_b).then_with(|| match tier_a {
                    // Tier 1 (background windows): oldest window recency first, then largest memory.
                    1 => a
                        .newest_window_seq
                        .cmp(&b.newest_window_seq)
                        .then_with(|| b.memory_bytes.cmp(&a.memory_bytes)),
                    // Tiers 0, 2, 3: largest measured memory first (no hardcoded server names).
                    _ => b
                        .memory_bytes
                        .cmp(&a.memory_bytes)
                        .then_with(|| a.newest_window_seq.cmp(&b.newest_window_seq)),
                })
            });

        let Some((idx, tier, server)) = next else {
            break;
        };
        evicted[idx] = true;
        projected_used = projected_used.saturating_sub(server.memory_bytes);
        projected_available = projected_available.saturating_add(server.memory_bytes);
        let reason = match tier {
            0 => PauseReason::Idle,
            1 => PauseReason::BackgroundMemory,
            _ => PauseReason::MemoryGuard {
                reason: SharedString::from(format_guard_reason(budget)),
                peak_bytes: server.memory_bytes,
            },
        };
        decisions.push(EvictionDecision {
            id: server.id,
            reason,
        });
    }

    GuardPlan {
        evict: decisions,
        projected_used_bytes: projected_used,
        projected_available_bytes: projected_available,
    }
}

fn format_guard_reason(budget: &DomainBudget) -> String {
    if budget.available_host_bytes < budget.reserve_bytes {
        format!(
            "available {} < reserve {}",
            crate::workspace::format_binary_size(budget.available_host_bytes),
            crate::workspace::format_binary_size(budget.reserve_bytes)
        )
    } else {
        format!(
            "used {} > budget {}",
            crate::workspace::format_binary_size(budget.used_lsp_bytes),
            crate::workspace::format_binary_size(budget.budget_bytes)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_servers_on_large_host_never_evict() {
        let now = Instant::now();
        let host = HostMemory {
            total_bytes: 64 * GIB,
            available_bytes: 40 * GIB,
            pressure: MemoryPressure::Normal,
        };
        let servers = vec![
            ServerSample {
                id: 1,
                memory_bytes: 350 * MIB,
                open_docs: 2,
                has_active_window: true,
                is_active_tab: true,
                newest_window_seq: 10,
                last_used: now,
                is_starting: false,
            },
            ServerSample {
                id: 2,
                memory_bytes: 350 * MIB,
                open_docs: 1,
                has_active_window: false,
                is_active_tab: false,
                newest_window_seq: 5,
                last_used: now,
                is_starting: false,
            },
            ServerSample {
                id: 3,
                memory_bytes: 350 * MIB,
                open_docs: 1,
                has_active_window: false,
                is_active_tab: false,
                newest_window_seq: 3,
                last_used: now,
                is_starting: false,
            },
        ];
        let used = servers.iter().map(|s| s.memory_bytes).sum();
        let budget =
            compute_domain_budget(host, used, LspMemoryGuard::Auto, None, GuardLevel::Normal);
        assert_eq!(budget.level, GuardLevel::Normal);
        let plan = evaluate_guard(&budget, &servers, now, LspMemoryGuard::Auto);
        assert!(plan.evict.is_empty());
    }

    #[test]
    fn evicts_oldest_background_window_first_and_protects_active_window() {
        let now = Instant::now();
        let host = HostMemory {
            total_bytes: 16 * GIB,
            available_bytes: 3 * GIB,
            pressure: MemoryPressure::Normal,
        };
        let servers = vec![
            ServerSample {
                id: 1,
                memory_bytes: 2 * GIB,
                open_docs: 2,
                has_active_window: true,
                is_active_tab: true,
                newest_window_seq: 20,
                last_used: now,
                is_starting: false,
            },
            ServerSample {
                id: 2,
                memory_bytes: 2 * GIB,
                open_docs: 1,
                has_active_window: false,
                is_active_tab: false,
                newest_window_seq: 8,
                last_used: now,
                is_starting: false,
            },
            ServerSample {
                id: 3,
                memory_bytes: 2 * GIB,
                open_docs: 1,
                has_active_window: false,
                is_active_tab: false,
                newest_window_seq: 2,
                last_used: now,
                is_starting: false,
            },
        ];
        let used = 6 * GIB;
        let budget =
            compute_domain_budget(host, used, LspMemoryGuard::Auto, None, GuardLevel::Normal);
        assert_eq!(budget.level, GuardLevel::Critical);
        let plan = evaluate_guard(&budget, &servers, now, LspMemoryGuard::Auto);
        assert_eq!(
            plan.evict,
            vec![
                EvictionDecision {
                    id: 3,
                    reason: PauseReason::BackgroundMemory,
                },
                EvictionDecision {
                    id: 2,
                    reason: PauseReason::BackgroundMemory,
                },
            ]
        );
    }

    #[test]
    fn external_memory_pressure_triggers_background_then_active_eviction() {
        let now = Instant::now();
        let host = HostMemory {
            total_bytes: 16 * GIB,
            available_bytes: 1500 * MIB, // Below 2.88 GiB reserve!
            pressure: MemoryPressure::Normal,
        };
        let servers = vec![ServerSample {
            id: 1,
            memory_bytes: 1800 * MIB,
            open_docs: 1,
            has_active_window: true,
            is_active_tab: true,
            newest_window_seq: 10,
            last_used: now,
            is_starting: false,
        }];
        let budget = compute_domain_budget(
            host,
            1800 * MIB,
            LspMemoryGuard::Auto,
            None,
            GuardLevel::Normal,
        );
        assert_eq!(budget.level, GuardLevel::Critical);
        let plan = evaluate_guard(&budget, &servers, now, LspMemoryGuard::Auto);
        assert_eq!(plan.evict.len(), 1);
        assert_eq!(plan.evict[0].id, 1);
        assert!(matches!(
            plan.evict[0].reason,
            PauseReason::MemoryGuard { .. }
        ));
    }

    #[test]
    fn idle_zero_doc_server_is_reaped_and_hysteresis_holds_elevated() {
        let now = Instant::now();
        let old = now - Duration::from_secs(70);
        let host = HostMemory {
            total_bytes: 16 * GIB,
            available_bytes: 8 * GIB,
            pressure: MemoryPressure::Normal,
        };
        // 35% of 16 GiB = 5.6 GiB budget; 70% = 3.92 GiB (between 0.65 and 0.75)
        let used = (5.6 * GIB as f64 * 0.70) as u64;
        let normal =
            compute_domain_budget(host, used, LspMemoryGuard::Auto, None, GuardLevel::Normal);
        assert_eq!(normal.level, GuardLevel::Normal);
        let held =
            compute_domain_budget(host, used, LspMemoryGuard::Auto, None, GuardLevel::Elevated);
        assert_eq!(held.level, GuardLevel::Elevated);

        let servers = vec![ServerSample {
            id: 42,
            memory_bytes: 500 * MIB,
            open_docs: 0,
            has_active_window: true,
            is_active_tab: false,
            newest_window_seq: 1,
            last_used: old,
            is_starting: false,
        }];
        let plan = evaluate_guard(&normal, &servers, now, LspMemoryGuard::Auto);
        assert_eq!(
            plan.evict,
            vec![EvictionDecision {
                id: 42,
                reason: PauseReason::Idle,
            }]
        );
    }
}
