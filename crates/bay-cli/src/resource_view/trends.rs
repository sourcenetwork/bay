//! Time, not observation count, determines horizontal position. Do not
//! interpolate gaps or compare percentages from different denominators.
use super::{Sample, WINDOW, Window, bytes, now_ms, percent};

type Reading = fn(&Sample) -> Option<f64>;
type DisplayValue = fn(Option<f64>) -> String;

struct Chart<'a> {
    window: &'a Window,
    slots: [Option<&'a Sample>; WINDOW],
    cursor: usize,
    first: usize,
    end: usize,
}

impl<'a> Chart<'a> {
    fn new(window: &'a Window, offset: usize, width: usize) -> Self {
        let latest = window.0.back().unwrap().monotonic_ms;
        let mut slots = [None; WINDOW];
        let mut cursor = WINDOW - 1;
        for (i, sample) in window.0.iter().rev().enumerate() {
            let column = WINDOW - 1 - ((latest - sample.monotonic_ms) / 1000) as usize;
            slots[column].get_or_insert(sample);
            if i == offset {
                slots[column] = Some(sample);
                cursor = column;
            }
        }
        let size = width.saturating_sub(10).min(WINDOW);
        let first = cursor.saturating_sub(size / 2).min(WINDOW - size);
        Self {
            window,
            slots,
            cursor,
            first,
            end: first + size,
        }
    }

    fn series(&self, label: &str, value: Reading, format: DisplayValue) -> [String; 2] {
        let read = |s: &Option<&Sample>| s.and_then(value);
        let peak = self.window.0.iter().filter_map(value).reduce(f64::max);
        let mut plot = String::with_capacity(10 + self.end - self.first);
        plot.push_str(label);
        plot.extend(std::iter::repeat_n(' ', 10 - label.len()));
        for slot in &self.slots[self.first..self.end] {
            let mark = match read(slot) {
                None => '?',
                Some(0.) => '_',
                Some(n) => (b'0' + (9. * n / peak.unwrap()).ceil().clamp(1., 9.) as u8) as char,
            };
            plot.push(mark);
        }
        let selected = format(read(&self.slots[self.cursor]));
        [plot, format!("   at ^ {selected}   peak {}", format(peak))]
    }
}

fn amount(value: Option<f64>) -> String {
    bytes(value.map(|n| n as u64))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum View {
    Values,
    Usage,
    Pressure,
}

pub(super) fn render(window: &Window, offset: usize, width: usize, view: View) -> Vec<String> {
    let chart = Chart::new(window, offset, width);
    let now = now_ms();
    let selected = window.0[window.0.len() - 1 - offset].aged(now);
    let mut rows = vec![
        format!(
            "{:?} | age {} ms | 1s per column",
            selected.state,
            now.saturating_sub(selected.monotonic_ms)
        ),
        format!(
            "{:10}{:gap$}^",
            "Cursor",
            "",
            gap = chart.cursor - chart.first
        ),
        "_ zero | 1-9 to row peak | ? no data".into(),
    ];
    if view == View::Pressure {
        rows[2] = "PSI 10s | _ zero | 1-9 row peak | ? no data".into();
        rows.extend(chart.series("Run CPU", |s| s.scope?.pressure.cpu, percent));
        rows.extend(chart.series("Host CPU", |s| s.host.pressure.cpu, percent));
        rows.extend(chart.series("Run RAM", |s| s.scope?.pressure.memory, percent));
        rows.extend(chart.series("Host RAM", |s| s.host.pressure.memory, percent));
        rows.extend(chart.series("Run I/O", |s| s.scope?.pressure.io, percent));
        rows.extend(chart.series("Host I/O", |s| s.host.pressure.io, percent));
        rows.push("Time with at least one task stalled.".into());
        rows.push(format!(
            "Not utilization. {}s hidden on right.",
            WINDOW - chart.end
        ));
        return rows;
    }
    rows.extend(chart.series("Run CPU", |s| s.scope?.cpu_percent, percent));
    rows.extend(chart.series("Run RAM", |s| Some(s.scope?.memory_bytes? as f64), amount));
    rows.extend(chart.series(
        "Read/s",
        |s| Some(s.scope?.read_bytes_per_second? as f64),
        amount,
    ));
    rows.extend(chart.series(
        "Write/s",
        |s| Some(s.scope?.write_bytes_per_second? as f64),
        amount,
    ));
    rows.extend(chart.series("Host CPU", |s| s.host.cpu_busy_percent, percent));
    rows.extend(chart.series(
        "Available",
        |s| Some(s.host.memory_available_bytes? as f64),
        amount,
    ));
    rows.push("Run CPU: one core. Host CPU: whole host.".into());
    rows.push(format!(
        "Available: host RAM. {}s hidden on right.",
        WINDOW - chart.end
    ));
    rows
}
