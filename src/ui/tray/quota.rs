use super::TraySnapshot;
use crate::core::agent_quota::{Balance, PROVIDERS, Period, Provider, QuotaWindow, Remaining};
use crate::ui::i18n::{L10nKey, t, t_fmt};
use gpui::http_client::HttpClient;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct QuotaBars {
    pub provider: Provider,
    pub values: Vec<Remaining>,
}

pub(super) struct Poll {
    revision: u64,
    started: Instant,
    task: Option<smol::Task<Result<Balance, L10nKey>>>,
    result: Option<Result<Balance, L10nKey>>,
}

impl Poll {
    async fn read(
        slot: &mut Option<Self>,
        provider: Provider,
        http: Arc<dyn HttpClient>,
    ) -> Option<&Result<Balance, L10nKey>> {
        let revision = provider.revision();
        if slot.as_ref().is_none_or(|s| {
            s.revision != revision
                || (s.task.is_none() && s.started.elapsed() >= Duration::from_secs(300))
        }) {
            let previous = slot
                .as_ref()
                .filter(|s| s.revision == revision)
                .and_then(|s| s.result.clone());
            *slot = Some(Self {
                revision,
                started: Instant::now(),
                task: Some(smol::spawn(provider.fetch(http))),
                result: previous,
            });
        }
        let poll = slot.as_mut().unwrap();
        if let Some(task) = &mut poll.task
            && let Some(result) = smol::future::poll_once(task).await
        {
            poll.result = Some(result);
            poll.task = None;
        }
        poll.result.as_ref()
    }
}

fn period_label(period: Period, compact: bool) -> String {
    match period {
        Period::Monthly if compact => "1mo".into(),
        Period::Monthly => t(L10nKey::QuotaMonthly).into(),
        Period::Primary => t(L10nKey::QuotaPrimary).into(),
        Period::Secondary => t(L10nKey::QuotaSecondary).into(),
        Period::Seconds(604800) if !compact => t(L10nKey::QuotaWeekly).into(),
        Period::Seconds(n) => {
            for (unit, suffix, key) in [
                (86400, "d", L10nKey::QuotaDays),
                (3600, "h", L10nKey::QuotaHours),
                (60, "m", L10nKey::QuotaMinutes),
            ] {
                if n % unit == 0 {
                    let count = n / unit;
                    return if compact {
                        format!("{count}{suffix}")
                    } else {
                        t_fmt(key, &[("n", &count.to_string())])
                    };
                }
            }
            format!("{n}s")
        }
    }
}
fn amount(remaining: Remaining, compact: bool) -> String {
    match remaining {
        Remaining::Percent(n) => format!("{n}%"),
        Remaining::Unlimited if compact => "∞".into(),
        Remaining::Unlimited => t(L10nKey::QuotaUnlimited).into(),
    }
}

fn detail(row: &QuotaWindow) -> String {
    let mut label = period_label(row.period, false);
    if let Some(pool) = &row.pool {
        label = format!("{pool} · {label}");
    }
    let mut line = format!(
        "{}   {}",
        label,
        t_fmt(
            L10nKey::QuotaRemaining,
            &[("value", &amount(row.remaining, false))]
        )
    );
    if let Some(utc) = row
        .reset
        .and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok())
    {
        let (when, zone) = match time::UtcOffset::local_offset_at(utc) {
            Ok(offset) => (utc.to_offset(offset), ""),
            Err(_) => (utc, " UTC"),
        };
        let stamp = format!(
            "{:02}-{:02} {:02}:{:02}{zone}",
            u8::from(when.month()),
            when.day(),
            when.hour(),
            when.minute()
        );
        line.push_str("   ·   ");
        line.push_str(&t_fmt(L10nKey::QuotaResetAt, &[("time", &stamp)]));
    }
    line
}

pub(super) async fn update(
    snap: &mut TraySnapshot,
    polls: &mut [Option<Poll>; 2],
    selected: [bool; 2],
    http: Arc<dyn HttpClient>,
) {
    let mut titles = Vec::new();
    snap.quota_sections.clear();
    snap.quota_bars.clear();
    for (i, provider) in PROVIDERS.into_iter().enumerate() {
        if !selected[i] {
            polls[i] = None;
            continue;
        }
        let result = Poll::read(&mut polls[i], provider, http.clone()).await;
        let name = provider.name();
        let mut values = Vec::new();
        let (summary, lines) = match result {
            Some(Ok(windows)) => {
                let main_pool = windows.first().and_then(|row| row.pool.as_ref());
                let mut rows: Vec<_> = windows
                    .iter()
                    .filter(|row| row.pool.as_ref() == main_pool)
                    .collect();
                rows.sort_by_key(|row| match row.period {
                    Period::Seconds(n) => n,
                    Period::Monthly => 30 * 86400,
                    Period::Primary => 0,
                    Period::Secondary => u64::MAX,
                });
                let mut labels = Vec::with_capacity(rows.len());
                for row in rows {
                    values.push(row.remaining);
                    labels.push(format!(
                        "{} {}",
                        period_label(row.period, true),
                        amount(row.remaining, true)
                    ));
                }
                (labels.join("  "), windows.iter().map(detail).collect())
            }
            Some(Err(err)) => ("—".into(), vec![t(*err).into()]),
            None => ("…".into(), vec![t(L10nKey::QuotaConnecting).into()]),
        };
        titles.push(format!("{name} {summary}"));
        snap.quota_sections.push((name.into(), lines));
        snap.quota_bars.push(QuotaBars { provider, values });
    }
    snap.quota_title = titles.join(" · ");
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::http_client::FakeHttpClient;

    #[test]
    fn selection_tracks_settings_without_open_panes() {
        let mut snap = TraySnapshot::default();
        let mut polls = PROVIDERS.map(|provider| {
            Some(Poll {
                revision: provider.revision(),
                started: Instant::now(),
                task: None,
                result: Some(Ok(vec![QuotaWindow {
                    period: Period::Seconds(18000),
                    remaining: Remaining::Percent(37),
                    reset: None,
                    pool: None,
                }])),
            })
        });
        let http = FakeHttpClient::with_404_response();
        smol::block_on(update(&mut snap, &mut polls, [true, true], http.clone()));
        assert_eq!(snap.quota_title, "Codex 5h 37% · Droid 5h 37%");
        smol::block_on(update(&mut snap, &mut polls, [false, true], http.clone()));
        assert_eq!(snap.quota_title, "Droid 5h 37%");
        assert_eq!(snap.quota_bars.len(), 1);
        assert!(snap.quota_bars[0].provider == Provider::Droid);
        assert_eq!(snap.quota_bars[0].values, [Remaining::Percent(37)]);
        assert!(polls[0].is_none());
        smol::block_on(update(&mut snap, &mut polls, [false, false], http));
        assert!(snap.quota_title.is_empty());
        assert!(snap.quota_bars.is_empty());
        assert_eq!(snap.tooltip(), "tty7");
    }
}
