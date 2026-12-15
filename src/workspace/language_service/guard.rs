use std::time::{Duration, Instant};

use crate::process_memory::{HostMemory, MemoryPressure};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
const RESERVE_PCT: f64 = 0.18;
const CAP_PCT: f64 = 0.35;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::workspace) enum GuardLevel {
    #[default]
    Normal,
    Elevated,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EvictKind {
    Idle,
    MemoryGuard { peak_bytes: u64 },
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
    pub(super) fn fallback(used_lsp_bytes: u64) -> Self {
        let fallback_total = 16 * GIB;
        let host = HostMemory {
            total_bytes: fallback_total,
            available_bytes: fallback_total.saturating_sub(used_lsp_bytes),
            pressure: MemoryPressure::Normal,
        };
        compute_domain_budget(host, used_lsp_bytes, GuardLevel::Normal)
    }
}

pub(super) fn compute_domain_budget(
    host: HostMemory,
    used_lsp_bytes: u64,
    previous_level: GuardLevel,
) -> DomainBudget {
    let total = host.total_bytes.max(512 * MIB);
    let available = host.available_bytes.min(total);
    let min_reserve = if total <= 8 * GIB {
        1536 * MIB
    } else {
        2 * GIB
    };
    let max_reserve = 6 * GIB;

    let reserve_bytes = ((total as f64 * RESERVE_PCT) as u64)
        .clamp(min_reserve, max_reserve)
        .min(total / 2);

    let static_cap = (total as f64 * CAP_PCT) as u64;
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
    pub is_active_tab: bool,
    pub last_used: Instant,
    pub is_starting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EvictionDecision {
    pub id: usize,
    pub kind: EvictKind,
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
) -> GuardPlan {
    let mut projected_used = budget.used_lsp_bytes;
    let mut projected_available = budget.available_host_bytes;
    let mut evicted = vec![false; servers.len()];
    let mut decisions = Vec::new();

    // Phase 1: Under normal memory, only reap zero-document servers idle for 10 minutes.
    for (idx, server) in servers.iter().enumerate() {
        if server.open_docs == 0
            && !server.is_starting
            && now.saturating_duration_since(server.last_used) >= IDLE_TIMEOUT
        {
            evicted[idx] = true;
            projected_used = projected_used.saturating_sub(server.memory_bytes);
            projected_available = projected_available.saturating_add(server.memory_bytes);
            decisions.push(EvictionDecision {
                id: server.id,
                kind: EvictKind::Idle,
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

    // Phase 2: Under Elevated/Critical pressure, actively reclaim down to target levels.
    let (target_used, target_available) = match budget.level {
        GuardLevel::Normal => unreachable!(),
        GuardLevel::Elevated => (
            (budget.budget_bytes as f64 * 0.65) as u64,
            (budget.reserve_bytes as f64 * 1.25) as u64,
        ),
        GuardLevel::Critical => (
            (budget.budget_bytes as f64 * 0.50) as u64,
            (budget.reserve_bytes as f64 * 1.50) as u64,
        ),
    };

    loop {
        let need_reclaim = projected_used > target_used || projected_available < target_available;
        if !need_reclaim {
            break;
        }
        let remaining_active_tabs = servers
            .iter()
            .enumerate()
            .filter(|(idx, server)| !evicted[*idx] && server.is_active_tab)
            .count();

        let next = servers
            .iter()
            .enumerate()
            .filter(|(idx, _)| !evicted[*idx])
            .filter_map(|(idx, server)| {
                let tier = if server.open_docs == 0 {
                    0_u8
                } else if !server.is_active_tab {
                    1_u8
                } else if budget.level == GuardLevel::Critical || remaining_active_tabs > 1 {
                    2_u8
                } else {
                    return None;
                };
                Some((idx, tier, server))
            })
            .min_by(|(_, tier_a, a), (_, tier_b, b)| {
                tier_a.cmp(tier_b).then_with(|| match tier_a {
                    2 if budget.level == GuardLevel::Elevated => a
                        .last_used
                        .cmp(&b.last_used)
                        .then_with(|| b.memory_bytes.cmp(&a.memory_bytes)),
                    _ => b
                        .memory_bytes
                        .cmp(&a.memory_bytes)
                        .then_with(|| a.last_used.cmp(&b.last_used)),
                })
            });

        let Some((idx, tier, server)) = next else {
            break;
        };
        evicted[idx] = true;
        projected_used = projected_used.saturating_sub(server.memory_bytes);
        projected_available = projected_available.saturating_add(server.memory_bytes);
        let kind = if tier == 0 {
            EvictKind::Idle
        } else {
            EvictKind::MemoryGuard {
                peak_bytes: server.memory_bytes,
            }
        };
        decisions.push(EvictionDecision {
            id: server.id,
            kind,
        });
    }

    GuardPlan {
        evict: decisions,
        projected_used_bytes: projected_used,
        projected_available_bytes: projected_available,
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
                is_active_tab: true,
                last_used: now,
                is_starting: false,
            },
            ServerSample {
                id: 2,
                memory_bytes: 350 * MIB,
                open_docs: 1,
                is_active_tab: false,
                last_used: now - Duration::from_secs(30),
                is_starting: false,
            },
            ServerSample {
                id: 3,
                memory_bytes: 350 * MIB,
                open_docs: 1,
                is_active_tab: true,
                last_used: now - Duration::from_secs(60),
                is_starting: false,
            },
        ];
        let used = servers.iter().map(|s| s.memory_bytes).sum();
        let budget = compute_domain_budget(host, used, GuardLevel::Normal);
        assert_eq!(budget.level, GuardLevel::Normal);
        let plan = evaluate_guard(&budget, &servers, now);
        assert!(plan.evict.is_empty());
    }

    #[test]
    fn elevated_actively_evicts_inactive_tabs_and_older_extra_active_servers() {
        let now = Instant::now();
        let host = HostMemory {
            total_bytes: 16 * GIB,
            available_bytes: 4000 * MIB,
            pressure: MemoryPressure::Normal,
        };
        let servers = vec![
            ServerSample {
                id: 1,
                memory_bytes: 1800 * MIB,
                open_docs: 2,
                is_active_tab: true,
                last_used: now,
                is_starting: false,
            },
            ServerSample {
                id: 2,
                memory_bytes: 500 * MIB,
                open_docs: 1,
                is_active_tab: false,
                last_used: now - Duration::from_secs(10),
                is_starting: false,
            },
            ServerSample {
                id: 3,
                memory_bytes: 2200 * MIB,
                open_docs: 1,
                is_active_tab: true,
                last_used: now - Duration::from_secs(30),
                is_starting: false,
            },
        ];
        let used = 4500 * MIB;
        let budget = compute_domain_budget(host, used, GuardLevel::Normal);
        assert_eq!(budget.level, GuardLevel::Elevated);
        let plan = evaluate_guard(&budget, &servers, now);
        assert_eq!(
            plan.evict,
            vec![
                EvictionDecision {
                    id: 2,
                    kind: EvictKind::MemoryGuard {
                        peak_bytes: 500 * MIB,
                    },
                },
                EvictionDecision {
                    id: 3,
                    kind: EvictKind::MemoryGuard {
                        peak_bytes: 2200 * MIB,
                    },
                },
            ]
        );
    }

    #[test]
    fn critical_aggressively_evicts_even_last_active_server_to_prevent_oom() {
        let now = Instant::now();
        let host = HostMemory {
            total_bytes: 16 * GIB,
            available_bytes: 1500 * MIB,
            pressure: MemoryPressure::Normal,
        };
        let servers = vec![ServerSample {
            id: 1,
            memory_bytes: 1800 * MIB,
            open_docs: 1,
            is_active_tab: true,
            last_used: now,
            is_starting: false,
        }];
        let budget = compute_domain_budget(host, 1800 * MIB, GuardLevel::Normal);
        assert_eq!(budget.level, GuardLevel::Critical);
        let plan = evaluate_guard(&budget, &servers, now);
        assert_eq!(
            plan.evict,
            vec![EvictionDecision {
                id: 1,
                kind: EvictKind::MemoryGuard {
                    peak_bytes: 1800 * MIB,
                },
            }]
        );
    }

    #[test]
    fn idle_zero_doc_server_reaped_after_ten_minutes_and_hysteresis_holds_elevated() {
        let now = Instant::now();
        let host = HostMemory {
            total_bytes: 16 * GIB,
            available_bytes: 8 * GIB,
            pressure: MemoryPressure::Normal,
        };
        // 35% of 16 GiB = 5.6 GiB budget; 70% = 3.92 GiB (between 0.65 and 0.75)
        let used = (5.6 * GIB as f64 * 0.70) as u64;
        let normal = compute_domain_budget(host, used, GuardLevel::Normal);
        assert_eq!(normal.level, GuardLevel::Normal);
        let held = compute_domain_budget(host, used, GuardLevel::Elevated);
        assert_eq!(held.level, GuardLevel::Elevated);

        let seventy_secs = vec![ServerSample {
            id: 42,
            memory_bytes: 500 * MIB,
            open_docs: 0,
            is_active_tab: false,
            last_used: now - Duration::from_secs(70),
            is_starting: false,
        }];
        assert!(evaluate_guard(&normal, &seventy_secs, now).evict.is_empty());

        let ten_minutes = vec![ServerSample {
            id: 42,
            memory_bytes: 500 * MIB,
            open_docs: 0,
            is_active_tab: false,
            last_used: now - Duration::from_secs(600),
            is_starting: false,
        }];
        let plan = evaluate_guard(&normal, &ten_minutes, now);
        assert_eq!(
            plan.evict,
            vec![EvictionDecision {
                id: 42,
                kind: EvictKind::Idle,
            }]
        );
    }
}
