//! `SystemMonitor --cli ai …`: headless AI usage reports, refreshes and exports.
//!
//! Works in every build (also the static GUI-less core). No command ever prints
//! credentials; values that could contain secrets are masked. Refresh performs only
//! read-only provider calls (no inference).
use crate::ai::{self, aggregate, bench, detect, net, store, timeutil, worker};
use crate::linux::{fmt_ts, human_duration};

pub const USAGE: &str = "\
AI usage (text mode)

  SystemMonitor --cli ai [command] [options]

Commands:
  status           one-shot summary across all enabled accounts (default)
  providers        provider capability matrix + what was detected on this machine
  accounts         account table (status, plan, quotas, last sync)
  models           model catalog (cached; add --refresh to fetch)
  usage            daily token usage with source labels
  quotas           quota/limit windows per account with resets
  costs            reported vs estimated spend, per provider/model, forecast
  history          daily history (same as usage, all days kept)
  compare          model comparison table + rankings (benchmarks when recorded)
  refresh [id..]   refresh accounts now (accepts id, alias or provider id)
  json             full state as JSON
  export csv|json  write an export file into ~/.config/SystemMonitor/
  benchmarks       recorded benchmark results (add: benchmarks add MODEL BENCH SCORE SOURCE DATE)
  offline on|off   toggle offline mode (no provider network calls)

Options:
  --provider ID --account ID --model NAME --since DATE --until DATE
  --offline        skip all network access for this command (cached data only)
  --days N         window for usage/costs/history (default 30)
";

pub fn run(rest: &[String]) -> i32 {
    let offline_flag = rest.iter().any(|a| a == "--offline");
    let cmd = rest.first().map(String::as_str).unwrap_or("status");
    let args: Vec<String> = rest
        .iter()
        .skip(1)
        .filter(|a| !a.starts_with("--days"))
        .cloned()
        .collect();
    let days = rest
        .iter()
        .position(|a| a == "--days")
        .and_then(|i| rest.get(i + 1))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(30)
        .clamp(1, 3650);

    let mut cfg = store::AiConfig::load();
    if offline_flag {
        cfg.settings.offline = true;
    }
    let usage = store::AiUsage::load();
    let cache = store::ModelCache::load();

    match cmd {
        "status" => status(&cfg, &usage, &cache),
        "providers" => providers(&cfg),
        "accounts" => accounts(&cfg, &usage),
        "models" => models(&cfg, &cache, &args),
        "usage" | "history" => usage_table(&cfg, &usage, &args, days),
        "quotas" => quotas(&cfg, &usage),
        "costs" => costs(&cfg, &usage, &cache, days),
        "compare" => compare(&cfg, &cache, &args),
        "refresh" => refresh(&mut cfg, &rest[1..]),
        "json" => json(&cfg, &usage),
        "export" => export(
            &cfg,
            &usage,
            args.first().map(String::as_str).unwrap_or("csv"),
        ),
        "benchmarks" => benchmarks(&args),
        "offline" => offline(&mut cfg, args.first().map(String::as_str).unwrap_or("")),
        "help" | "-h" | "--help" => {
            print!("{USAGE}");
            0
        }
        other => {
            eprintln!("unknown ai command '{other}'\n\n{USAGE}");
            2
        }
    }
}

fn http_for(settings: &store::AiSettings) -> net::Http {
    net::Http::new().offline(settings.offline)
}

fn status(cfg: &store::AiConfig, usage: &store::AiUsage, cache: &store::ModelCache) -> i32 {
    let mut models = 0usize;
    for p in ai::Provider::ALL {
        models += cache.any(p.id()).map(<[ai::ModelInfo]>::len).unwrap_or(0);
    }
    let s = aggregate::summarize(cfg, usage, &aggregate::Filter::default(), models);
    println!(
        "AI accounts: {} active of {} · providers connected: {} · models known: {}",
        s.accounts_active, s.accounts_total, s.providers_connected, models
    );
    let t = &s.tokens;
    println!(
        "Tokens (kept history): total {} · input {} · cached read {} · cache write {} · output {} (reasoning {}) · requests {}",
        crate::ai::cli_num(t.total()),
        crate::ai::cli_num(t.input),
        crate::ai::cli_num(t.cached_read),
        crate::ai::cli_num(t.cache_write),
        crate::ai::cli_num(t.output),
        crate::ai::cli_num(t.reasoning),
        crate::ai::cli_num(t.requests)
    );
    if !s.cost_reported.is_empty() {
        let costs: Vec<String> = s
            .cost_reported
            .iter()
            .map(|(c, v)| format!("{v:.2} {c}"))
            .collect();
        println!(
            "Reported spend: {} (official provider data)",
            costs.join(" + ")
        );
    }
    match s.cost_estimated_usd {
        Some(c) => println!("Estimated spend: {c:.2} USD (calculated from published prices)"),
        None => {
            println!("Estimated spend: unavailable (no published prices matched the used models)")
        }
    }
    if !s.subscription_monthly.is_empty() {
        let subs: Vec<String> = s
            .subscription_monthly
            .iter()
            .map(|(c, v)| format!("{v:.2} {c}"))
            .collect();
        println!(
            "Subscriptions: {}/month {}",
            if s.subscription_monthly.len() == 1 {
                ""
            } else {
                "across currencies: "
            },
            subs.join(" + ")
        );
    }
    if !s.credits.is_empty() {
        let cr: Vec<String> = s
            .credits
            .iter()
            .map(|(c, v)| format!("{v:.2} {c}"))
            .collect();
        println!("Credits remaining: {} (official)", cr.join(" + "));
    }
    if let Some(m) = &s.most_used_model {
        println!("Most used model: {m}");
    }
    if !s.approaching_limit.is_empty() {
        for a in &s.approaching_limit {
            println!("Approaching limit: {a}");
        }
    }
    let now = crate::linux::now_secs();
    for (alias, r) in s.upcoming_resets.iter().take(5) {
        println!(
            "Next reset: {alias} in {}",
            human_duration(r.saturating_sub(now))
        );
    }
    println!(
        "Data sources: official = provider API · local = the provider's own logs on this machine · estimated = calculated from published prices"
    );
    0
}

fn human_u64(v: u64) -> String {
    if v >= 1_000_000_000 {
        format!("{:.2}B", v as f64 / 1e9)
    } else if v >= 1_000_000 {
        format!("{:.2}M", v as f64 / 1e6)
    } else if v >= 1_000 {
        format!("{:.1}k", v as f64 / 1e3)
    } else {
        v.to_string()
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!(
            "{}…",
            s.chars().take(n.saturating_sub(1)).collect::<String>()
        )
    }
}

fn providers(cfg: &store::AiConfig) -> i32 {
    let dets = detect::scan();
    println!(
        "{:<26} {:<12} {:<28} {}",
        "PROVIDER", "DETECTED", "SUPPORTED", "NOTES"
    );
    for row in ai::providers::matrix() {
        let det = dets.iter().find(|d| d.provider == row.provider);
        let status = match det {
            Some(d) => d.status.short(),
            None => {
                if cfg.accounts.iter().any(|a| a.provider == row.provider) {
                    "configured".into()
                } else {
                    "-".into()
                }
            }
        };
        println!(
            "{:<26} {:<12} {:<28} {}",
            row.provider.id(),
            status,
            row.capabilities.supports().join(", "),
            row.notes
        );
    }
    0
}

fn accounts(cfg: &store::AiConfig, usage: &store::AiUsage) -> i32 {
    if cfg.accounts.is_empty() {
        println!(
            "No accounts yet. Detected tools are added automatically; use the GUI (AI Usage → Accounts) to add API keys."
        );
        return 0;
    }
    println!(
        "{:<28} {:<12} {:<16} {:<14} {:<20} {}",
        "ACCOUNT", "PROVIDER", "STATUS", "PLAN", "LAST SYNC", "DATA"
    );
    for a in &cfg.accounts {
        let st = usage.latest.get(&a.id);
        let plan = st
            .and_then(|s| s.subscription.as_ref())
            .map(|s| s.plan.clone())
            .unwrap_or_else(|| "-".into());
        let sync = st
            .and_then(|s| s.last_sync)
            .map(fmt_ts)
            .unwrap_or_else(|| "never".into());
        let data = st
            .map(|s| s.data_source_label())
            .unwrap_or_else(|| "never synchronized".into());
        println!(
            "{:<28} {:<12} {:<16} {:<14} {:<20} {}",
            truncate(&a.alias, 28),
            a.provider.id(),
            st.map(|s| s.auth.short())
                .unwrap_or_else(|| "unknown".into()),
            truncate(&plan, 14),
            sync,
            data
        );
        if let Some(st) = st {
            if let Some(e) = &st.last_error {
                println!("  last error: {e}");
            }
        }
    }
    0
}

fn models(cfg: &store::AiConfig, cache: &store::ModelCache, args: &[String]) -> i32 {
    let (filter, unknown) = aggregate::Filter::parse(args);
    if !unknown.is_empty() {
        for u in unknown {
            eprintln!("{u}");
        }
        return 2;
    }
    if args.iter().any(|a| a == "--refresh") {
        let mut cache2 = cache.clone();
        let http = http_for(&cfg.settings);
        worker::refresh_catalogs(&http, cfg, &mut cache2);
        return models_no_refresh(&cache2, &filter);
    }
    models_no_refresh(cache, &filter)
}

fn models_no_refresh(cache: &store::ModelCache, filter: &aggregate::Filter) -> i32 {
    let mut rows: Vec<&ai::ModelInfo> = vec![];
    for p in ai::Provider::ALL {
        if let Some(f) = filter.provider {
            if *p != f {
                continue;
            }
        }
        if let Some(m) = cache.any(p.id()) {
            rows.extend(m.iter());
        }
    }
    if rows.is_empty() {
        println!(
            "No model catalog cached yet. Run `SystemMonitor --cli ai models --refresh` while online."
        );
        return 0;
    }
    println!(
        "{:<44} {:<12} {:>10} {:>10} {:>12} {:>12} {}",
        "MODEL", "PROVIDER", "CONTEXT", "MAX OUT", "IN $/M", "OUT $/M", "CAPS"
    );
    for m in rows.iter().take(400) {
        let caps = [
            m.reasoning.then_some("R"),
            m.vision.then_some("V"),
            m.tools.then_some("T"),
            m.structured_output.then_some("S"),
            m.streaming.then_some("~"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<&str>>()
        .join("");
        println!(
            "{:<44} {:<12} {:>10} {:>10} {:>12} {:>12} {}",
            truncate(&m.id, 44),
            m.provider,
            m.context.map(human_u64).unwrap_or_else(|| "?".into()),
            m.max_output.map(human_u64).unwrap_or_else(|| "?".into()),
            m.price_in
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "?".into()),
            m.price_out
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "?".into()),
            caps
        );
    }
    println!(
        "{} models. Prices are per million tokens from the provider catalogs; ? = not published.",
        rows.len()
    );
    0
}

fn usage_table(cfg: &store::AiConfig, usage: &store::AiUsage, args: &[String], days: usize) -> i32 {
    let (mut filter, unknown) = aggregate::Filter::parse(args);
    if !unknown.is_empty() {
        for u in unknown {
            eprintln!("{u}");
        }
        return 2;
    }
    if filter.since_day.is_none() {
        filter.since_day =
            Some(timeutil::day_index(crate::linux::now_secs()).saturating_sub(days as u64 - 1));
    }
    let mut total = ai::Usage::default();
    let mut any = false;
    println!(
        "{:<12} {:<14} {:<26} {:>10} {:>10} {:>10} {:>10} {:>10} {:>8} {}",
        "DATE",
        "PROVIDER",
        "MODEL",
        "INPUT",
        "CACHED",
        "C-WRITE",
        "OUTPUT",
        "TOTAL",
        "REQ",
        "SOURCE"
    );
    for (day, r) in usage.rows() {
        if !filter.matches(day, &r) || r.usage.total() == 0 {
            continue;
        }
        any = true;
        total.add(&r.usage);
        println!(
            "{:<12} {:<14} {:<26} {:>10} {:>10} {:>10} {:>10} {:>10} {:>8} {}",
            timeutil::fmt_day(day),
            r.provider,
            truncate(&r.model, 26),
            human_u64(r.usage.input),
            human_u64(r.usage.cached_read),
            human_u64(r.usage.cache_write),
            human_u64(r.usage.output),
            human_u64(r.usage.total()),
            r.usage.requests,
            r.source.label()
        );
    }
    if any {
        println!(
            "{:<12} {:<14} {:<26} {:>10} {:>10} {:>10} {:>10} {:>10} {:>8} {}",
            "TOTAL",
            "",
            "",
            human_u64(total.input),
            human_u64(total.cached_read),
            human_u64(total.cache_write),
            human_u64(total.output),
            human_u64(total.total()),
            total.requests,
            ""
        );
        println!(
            "Cached, cache-write and reasoning tokens are distinct buckets; the total counts each token once."
        );
    } else {
        println!(
            "No usage recorded in the window.{}",
            if cfg.settings.offline {
                " (offline)"
            } else {
                ""
            }
        );
        println!(
            "Local collection reads the providers' own logs (Claude Code, Codex, vLLM); API usage needs a key with usage scope."
        );
    }
    0
}

fn quotas(cfg: &store::AiConfig, usage: &store::AiUsage) -> i32 {
    let now = crate::linux::now_secs();
    let mut any = false;
    for a in &cfg.accounts {
        let Some(st) = usage.latest.get(&a.id) else {
            continue;
        };
        if st.quotas.is_empty() {
            continue;
        }
        any = true;
        println!("{} ({}):", a.alias, a.provider.id());
        for q in &st.quotas {
            let pct = q
                .pct()
                .map(|p| format!("{:.0}%", p))
                .unwrap_or_else(|| "unavailable".into());
            let reset = q
                .resets_at
                .map(|r| format!("resets in {}", human_duration(r.saturating_sub(now))))
                .unwrap_or_else(|| "no reset time".into());
            println!(
                "  {:<28} {:<12} {} · {} · source: {}",
                truncate(&q.name, 28),
                q.window.label(),
                pct,
                reset,
                q.source.label()
            );
        }
    }
    if !any {
        println!(
            "No quota data available. Codex relays its rate-limit windows locally; OpenRouter reports credits; others are Unsupported (see `--cli ai providers`)."
        );
    }
    0
}

fn costs(
    cfg: &store::AiConfig,
    usage: &store::AiUsage,
    cache: &store::ModelCache,
    days: usize,
) -> i32 {
    let filter = aggregate::Filter {
        since_day: Some(
            timeutil::day_index(crate::linux::now_secs()).saturating_sub(days as u64 - 1),
        ),
        ..Default::default()
    };
    let mut by_provider: std::collections::BTreeMap<String, (f64, f64)> = Default::default(); // (reported, estimated)
    let mut by_model: std::collections::BTreeMap<String, (f64, Option<f64>)> = Default::default();
    let mut reported_total: std::collections::BTreeMap<String, f64> = Default::default();
    let mut estimated_total = 0.0;
    let mut any_est = false;
    for (day, r) in usage.rows() {
        if !filter.matches(day, &r) {
            continue;
        }
        let e = by_provider.entry(r.provider.clone()).or_default();
        if let Some((cur, v)) = r.cost_reported.iter().next() {
            e.0 += v;
            *reported_total.entry(cur.clone()).or_default() += v;
        }
        if let Some(c) = r.cost_estimated_usd {
            e.1 += c;
            estimated_total += c;
            any_est = true;
            let m = by_model
                .entry(if r.model.is_empty() {
                    "(unknown)".into()
                } else {
                    r.model.clone()
                })
                .or_default();
            m.1 = Some(m.1.unwrap_or(0.0) + c);
        }
    }
    for (day, r) in usage.rows() {
        if filter.matches(day, &r) && !r.model.is_empty() {
            let rep: f64 = r.cost_reported.values().sum();
            by_model.entry(r.model.clone()).or_default().0 += rep;
        }
    }
    println!("Cost report (last {days} days, UTC days):");
    if reported_total.is_empty() && !any_est {
        println!(
            "  No cost data. Reported costs need provider billing APIs (OpenRouter credits, Anthropic admin report, OpenAI usage scope, old Claude Code cost logs)."
        );
        println!(
            "  Estimates need published per-token prices (OpenRouter catalog) — none matched the used models yet."
        );
        return 0;
    }
    if !reported_total.is_empty() {
        let parts: Vec<String> = reported_total
            .iter()
            .map(|(c, v)| format!("{v:.2} {c}"))
            .collect();
        println!("  Reported (official): {}", parts.join(" + "));
    } else {
        println!("  Reported (official): unavailable");
    }
    if any_est {
        println!(
            "  Estimated (calculated from token counts and published prices): {estimated_total:.2} USD"
        );
    } else {
        println!("  Estimated: unavailable (no published prices matched)");
    }
    println!("  Per provider:");
    for (p, (rep, est)) in &by_provider {
        println!("    {p:<14} reported {rep:.2} · estimated {est:.2} USD");
    }
    println!("  Per model (top 10 by estimated cost):");
    let mut rows: Vec<_> = by_model.into_iter().collect();
    rows.sort_by(|a, b| {
        b.1.1
            .unwrap_or(0.0)
            .partial_cmp(&a.1.1.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for (m, (rep, est)) in rows.iter().take(10) {
        println!(
            "    {:<40} reported {rep:.2} · estimated {}",
            truncate(m, 40),
            est.map(|c| format!("{c:.2} USD"))
                .unwrap_or_else(|| "unavailable".into())
        );
    }
    if let Some(f) = aggregate::forecast(
        &series_for(usage, &filter, days),
        cfg.settings.monthly_budget_usd,
    ) {
        println!(
            "  Forecast: {:.2} USD over the next 30 days",
            f.projected_30d_usd
        );
        println!("  Assumptions: {}", f.assumptions);
        if let Some(d) = f.days_until_budget {
            println!(
                "  Budget: at this rate the configured budget ({:.2} USD) lasts {:.1} more days",
                cfg.settings.monthly_budget_usd, d
            );
        }
    }
    let credits: Vec<String> = cfg
        .accounts
        .iter()
        .filter_map(|a| usage.latest.get(&a.id))
        .flat_map(|st| st.balances.iter())
        .filter_map(|b| b.total.map(|t| format!("{:.2} {} official", t, b.currency)))
        .collect();
    if !credits.is_empty() {
        println!("  Credits: {}", credits.join(" · "));
    }
    let _ = cache;
    0
}

fn series_for(usage: &store::AiUsage, filter: &aggregate::Filter, days: usize) -> Vec<(u64, f64)> {
    let today = timeutil::day_index(crate::linux::now_secs());
    let start = today.saturating_sub(days as u64 - 1);
    let mut vals: std::collections::BTreeMap<u64, f64> =
        (start..=today).map(|d| (d, 0.0)).collect();
    for (day, r) in usage.rows() {
        if day >= start && filter.matches(day, &r) {
            *vals.entry(day).or_default() += r.cost_estimated_usd.unwrap_or(0.0);
        }
    }
    vals.into_iter().collect()
}

fn compare(_cfg: &store::AiConfig, cache: &store::ModelCache, args: &[String]) -> i32 {
    let benches = bench::Benchmarks::load();
    let (filter, unknown) = aggregate::Filter::parse(args);
    if !unknown.is_empty() {
        for u in unknown {
            eprintln!("{u}");
        }
        return 2;
    }
    let mut models: Vec<ai::ModelInfo> = vec![];
    for p in ai::Provider::ALL {
        if let Some(f) = filter.provider {
            if *p != f {
                continue;
            }
        }
        if let Some(m) = cache.any(p.id()) {
            models.extend(m.iter().cloned());
        }
    }
    if models.is_empty() {
        println!("No model catalog cached. Run `SystemMonitor --cli ai models --refresh` first.");
        return 0;
    }
    let sort = args
        .iter()
        .position(|a| a == "--sort")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
        .unwrap_or("cost");
    let cost_key = |m: &ai::ModelInfo| m.blended_cost().unwrap_or(f64::INFINITY);
    let mut rows: Vec<&ai::ModelInfo> = models.iter().collect();
    match sort {
        "context" => rows.sort_by(|a, b| b.context.unwrap_or(0).cmp(&a.context.unwrap_or(0))),
        "name" => rows.sort_by(|a, b| a.id.cmp(&b.id)),
        _ => rows.sort_by(|a, b| {
            cost_key(a)
                .partial_cmp(&cost_key(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
    }
    println!(
        "{:<44} {:<12} {:>10} {:>12} {:>12} {:>12} {}",
        "MODEL", "PROVIDER", "CONTEXT", "IN $/M", "OUT $/M", "BLENDED", "BENCHMARKS"
    );
    for m in rows.iter().take(50) {
        let bench_txt = bench::KNOWN_BENCHMARKS
            .iter()
            .filter_map(|b| {
                benches
                    .score_of(&m.id, b)
                    .map(|e| format!("{} {:.1}", short_bench(b), e.score))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        println!(
            "{:<44} {:<12} {:>10} {:>12} {:>12} {:>12} {}",
            truncate(&m.id, 44),
            m.provider,
            m.context.map(human_u64).unwrap_or_else(|| "?".into()),
            m.price_in
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "?".into()),
            m.price_out
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "?".into()),
            m.blended_cost()
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "?".into()),
            bench_txt
        );
    }
    println!("\nRankings (cached catalogs; sort with --sort cost|context|name):");
    if let Some(m) = rows
        .iter()
        .filter(|m| m.blended_cost().is_some())
        .min_by(|a, b| {
            cost_key(a)
                .partial_cmp(&cost_key(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    {
        println!(
            "  Lowest blended cost: {} ({:.2} $/M blended)",
            m.id,
            m.blended_cost().unwrap_or(0.0)
        );
    }
    if let Some(m) = rows
        .iter()
        .filter(|m| m.context.is_some())
        .max_by_key(|m| m.context.unwrap_or(0))
    {
        println!(
            "  Largest context: {} ({})",
            m.id,
            human_u64(m.context.unwrap_or(0))
        );
    }
    let free: Vec<&str> = rows
        .iter()
        .filter(|m| m.price_in == Some(0.0) && m.price_out == Some(0.0))
        .map(|m| m.id.as_str())
        .take(5)
        .collect();
    if !free.is_empty() {
        println!("  Free models (0 $/M in the catalog): {}", free.join(", "));
    }
    if !benches.entries.is_empty() {
        println!("\nBenchmark rankings (recorded in ai-benchmarks.json with sources and dates):");
        for b in benches.names() {
            if let Some(e) = benches.ranking(&b).first() {
                println!(
                    "  {b}: {} = {:.1} (source: {}, evaluated {})",
                    e.model, e.score, e.source, e.date
                );
            }
        }
    } else {
        println!(
            "\nNo benchmark results recorded. Add them with `--cli ai benchmarks add MODEL BENCH SCORE SOURCE DATE` (never bundled: scores differ by harness and date)."
        );
    }
    0
}

fn short_bench(b: &str) -> String {
    b.split_whitespace()
        .map(|w| w.chars().next().unwrap_or('?').to_string())
        .collect()
}

fn refresh(cfg: &mut store::AiConfig, rest: &[String]) -> i32 {
    let ids: Vec<String> = rest
        .iter()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .collect();
    let http = http_for(&cfg.settings);
    println!(
        "Refreshing {} (offline: {})…",
        if ids.is_empty() {
            "all enabled accounts".to_string()
        } else {
            format!("{} account(s)", ids.len())
        },
        cfg.settings.offline
    );
    let (ok, failed) = worker::refresh_once(&http, cfg, Some(&ids));
    println!("Refreshed {ok} account(s); {failed} failed.");
    if failed > 0 { 1 } else { 0 }
}

fn json(cfg: &store::AiConfig, usage: &store::AiUsage) -> i32 {
    println!("{}", store::export_json(cfg, usage));
    0
}

fn export(cfg: &store::AiConfig, usage: &store::AiUsage, what: &str) -> i32 {
    let today = timeutil::fmt_day(timeutil::day_index(crate::linux::now_secs()));
    match what {
        "csv" => match store::write_export(
            &format!("ai-usage-export-{today}.csv"),
            &store::export_csv(usage, &|_| true),
        ) {
            Ok(p) => {
                println!("Exported CSV to {} (0600, no credentials)", p.display());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        "json" => match store::write_export(
            &format!("ai-export-{today}.json"),
            &store::export_json(cfg, usage),
        ) {
            Ok(p) => {
                println!("Exported JSON to {} (0600, no credentials)", p.display());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        other => {
            eprintln!("usage: --cli ai export csv|json (got '{other}')");
            2
        }
    }
}

fn benchmarks(args: &[String]) -> i32 {
    let mut b = bench::Benchmarks::load();
    if args.first().map(String::as_str) == Some("add") {
        // add MODEL BENCH SCORE SOURCE DATE [VERSION] [CONDITIONS]
        let rest = &args[1..];
        if rest.len() < 5 {
            eprintln!(
                "usage: --cli ai benchmarks add MODEL BENCHMARK SCORE SOURCE DATE [VERSION] [CONDITIONS]"
            );
            return 2;
        }
        let Ok(score) = rest[2].parse::<f64>() else {
            eprintln!("score '{}' is not a number", rest[2]);
            return 2;
        };
        if timeutil::parse_day(&rest[4]).is_none() {
            eprintln!("date '{}' is not YYYY-MM-DD", rest[4]);
            return 2;
        }
        b.entries.push(bench::Entry {
            model: rest[0].clone(),
            benchmark: rest[1].clone(),
            score,
            source: rest[3].clone(),
            date: rest[4].clone(),
            version: rest.get(5).cloned().unwrap_or_default(),
            conditions: rest.get(6).cloned().unwrap_or_default(),
        });
        return match b.save() {
            Ok(()) => {
                println!(
                    "Recorded benchmark entry ({} entries total).",
                    b.entries.len()
                );
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    if b.entries.is_empty() {
        println!("No benchmark results recorded.");
        println!(
            "Record them with: --cli ai benchmarks add MODEL BENCHMARK SCORE SOURCE DATE [VERSION] [CONDITIONS]"
        );
        println!(
            "Known benchmark names: {}",
            bench::KNOWN_BENCHMARKS.join(", ")
        );
        return 0;
    }
    for name in b.names() {
        println!("{name}:");
        for e in b.ranking(&name) {
            println!(
                "  {:<44} {:>8.1}  source: {}  date: {}{}",
                truncate(&e.model, 44),
                e.score,
                e.source,
                e.date,
                if e.version.is_empty() {
                    String::new()
                } else {
                    format!("  version: {}", e.version)
                }
            );
        }
    }
    0
}

fn offline(cfg: &mut store::AiConfig, what: &str) -> i32 {
    match what {
        "on" | "off" => {
            cfg.settings.offline = what == "on";
            match cfg.save() {
                Ok(()) => {
                    println!(
                        "Offline mode is now {}.",
                        if cfg.settings.offline {
                            "ON (no provider network calls)"
                        } else {
                            "off"
                        }
                    );
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        _ => {
            println!(
                "Offline mode is {}.",
                if cfg.settings.offline { "ON" } else { "off" }
            );
            0
        }
    }
}
