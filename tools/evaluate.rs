//! Score timestamps against manually reviewed events. See docs/evaluation.md.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

const COLUMNS: [&str; 8] = [
    "line", "time", "heading", "event", "correct", "wrong", "omitted", "note",
];
const USAGE: &str = "Usage: evaluate sheet TIMESTAMPS
       evaluate score CASE.json ...
       evaluate compare-revisions BEFORE.json AFTER.json";

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = fs::read_to_string(path).with_context(|| path.display().to_string())?;
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| path.display().to_string())
}

#[derive(Serialize, Deserialize)]
struct Row {
    line: usize,
    time: String,
    heading: String,
    second: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

// The old evaluator accepted Unicode decimal digits. Convert only for arithmetic,
// keeping the original timestamp verbatim for matching existing worksheets.
fn ascii_digit(c: char) -> char {
    if c.is_ascii_digit() {
        return c;
    }
    static DECIMAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d").unwrap());
    // Unicode decimal digits occur in contiguous sets of 0..9, sometimes adjacent.
    let preceding = (0..c as u32)
        .rev()
        .map_while(char::from_u32)
        .take_while(|ch| DECIMAL.is_match(ch.encode_utf8(&mut [0; 4])))
        .count();
    char::from(b'0' + (preceding % 10) as u8)
}

fn timestamps(path: &Path) -> Result<Vec<Row>> {
    // Match splitlines(), counting CRLF as one line break.
    static BREAK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\r\n|[\n\r\x0B\x0C\x1C-\x1E\x85\u{2028}\u{2029}]").unwrap());
    static STAMP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^((\d+):([0-5]\d)(?::([0-5]\d))?)\s+(.+)$").unwrap());
    let data = fs::read_to_string(path).with_context(|| path.display().to_string())?;
    let mut rows = Vec::new();
    for (index, raw) in BREAK.split(data.trim_start_matches('\u{feff}')).enumerate() {
        let line = index + 1;
        if raw.trim().is_empty() {
            continue;
        }
        let parts = STAMP.captures(raw.trim()).with_context(|| {
            format!(
                "{}:{line}: expected M:SS or H:MM:SS and a heading",
                path.display()
            )
        })?;
        let mut second = 0_i64;
        for part in parts.iter().skip(2).take(3).flatten() {
            let value: i64 = part
                .as_str()
                .chars()
                .map(ascii_digit)
                .collect::<String>()
                .parse()?;
            second = second
                .checked_mul(60)
                .and_then(|n| n.checked_add(value))
                .context("timestamp too large")?;
        }
        rows.push(Row {
            line,
            time: parts[1].into(),
            heading: parts[5].into(),
            second,
            note: None,
        });
    }
    Ok(rows)
}

fn sheet(path: &Path, out: impl Write) -> Result<()> {
    let mut writer = csv::WriterBuilder::new().delimiter(b'\t').from_writer(out);
    writer.write_record(COLUMNS)?;
    for row in timestamps(path)? {
        writer.write_record([
            &row.line.to_string(),
            &row.time,
            &row.heading,
            "",
            "",
            "",
            "",
            "",
        ])?;
    }
    Ok(writer.flush()?)
}

type Span = [i64; 2];
type Fields = IndexMap<String, String>;

#[derive(Deserialize, Serialize)]
struct Event {
    id: String,
    heading: String,
    evidence: String,
    start: Span,
    // Preserve absent vs. empty maps when comparing reports with earlier versions.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "fields"
    )]
    names: Option<Fields>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "fields"
    )]
    numbers: Option<Fields>,
    #[serde(flatten)]
    metadata: BTreeMap<String, Value>,
}

fn fields<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<Fields>, D::Error> {
    Fields::deserialize(value).map(Some)
}

impl Event {
    fn spellings(&self) -> impl Iterator<Item = (&String, &String)> {
        self.names.iter().chain(&self.numbers).flatten()
    }
}

#[derive(Deserialize)]
struct Blind {
    intervals: Vec<Span>,
    events: Vec<Event>,
}

struct Survey {
    duration: i64,
    intervals: Vec<Span>,
    events: IndexMap<String, Event>,
}

impl Survey {
    fn new(duration: i64, mut blind: Blind, verified: Vec<Event>) -> Result<Self> {
        ensure!(duration > 0, "duration_seconds must be positive");
        blind.intervals.sort_unstable();
        let mut end = 0;
        for &[lo, hi] in &blind.intervals {
            ensure!(
                0 <= lo && lo < hi && hi <= duration,
                "invalid blind interval"
            );
            ensure!(end <= lo, "blind.intervals overlap");
            end = hi;
        }
        let mut events = IndexMap::new();
        for (source, entries) in [("blind", blind.events), ("verified", verified)] {
            for mut event in entries {
                let id = &event.id;
                ensure!(
                    !matches!(id.trim(), "" | "-" | "?") && !events.contains_key(id),
                    "invalid or repeated event ID {id:?}"
                );
                let [first, last] = event.start;
                ensure!(
                    0 <= first && first <= last && last < duration,
                    "{id}: invalid inclusive start window"
                );
                if source == "blind" {
                    ensure!(
                        blind
                            .intervals
                            .iter()
                            .any(|&[lo, hi]| lo <= first && last < hi),
                        "{id}: blind start window must be inside a surveyed interval"
                    );
                }
                ensure!(
                    !event.heading.trim().is_empty() && !event.evidence.trim().is_empty(),
                    "{id}: missing heading or evidence"
                );
                let mut distinct = BTreeSet::new();
                for (field, spelling) in event.spellings() {
                    ensure!(
                        !field.is_empty()
                            && field.trim() == field
                            && !field.contains('|')
                            && !spelling.trim().is_empty()
                            && distinct.insert(field),
                        "{id}: invalid or repeated spelling field {field:?}"
                    );
                }
                event.metadata.insert("source".into(), json!(source));
                events.insert(id.clone(), event);
            }
        }
        Ok(Self {
            duration,
            intervals: blind.intervals,
            events,
        })
    }
}

#[derive(Deserialize, Serialize)]
struct Match {
    #[serde(flatten)]
    row: Row,
    drift_seconds: i64,
    fields: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct Score {
    counts: BTreeMap<String, i64>,
    matched: BTreeMap<String, Match>,
    missed: Vec<String>,
    extra: Vec<Row>,
    duplicates: Vec<Value>,
    unassessed: Vec<Row>,
    uncertain: Vec<Row>,
}

fn judgments(
    record: &csv::StringRecord,
    event: Option<&Event>,
) -> Result<BTreeMap<String, String>> {
    let mut expected: BTreeSet<_> = event
        .into_iter()
        .flat_map(Event::spellings)
        .map(|(k, _)| k.as_str())
        .collect();
    let mut fields = BTreeMap::new();
    for status in 4..=6 {
        for field in record[status]
            .split('|')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            ensure!(
                expected.remove(field),
                "unexpected or repeated field {field:?}"
            );
            fields.insert(field.to_owned(), COLUMNS[status].to_owned());
        }
    }
    ensure!(
        expected.is_empty(),
        "missing spelling judgments for {expected:?}"
    );
    Ok(fields)
}

fn score_lines(input: &Path, review: &Path, survey: &Survey) -> Result<Score> {
    let rows = timestamps(input)?;
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(b'\t')
        .from_path(review)?;
    ensure!(
        reader.headers()?.iter().eq(COLUMNS),
        "unexpected worksheet columns"
    );
    let mut sheet = reader.records();
    let mut groups = IndexMap::<String, Vec<Match>>::new();
    let (mut extra, mut unassessed, mut uncertain) = (vec![], vec![], vec![]);
    let (mut wrong_names, mut wrong_numbers) = (0, 0);
    let lines = rows.len();
    let out_of_recording = rows
        .iter()
        .filter(|row| row.second >= survey.duration)
        .count();

    for mut row in rows {
        let location = format!("{} (line {})", review.display(), row.line);
        let record = sheet
            .next()
            .context("worksheet is shorter than timestamp file")??;
        ensure!(
            record[0] == row.line.to_string() && record[1] == row.time && record[2] == row.heading,
            "{location}: the worksheet belongs to different output"
        );
        row.note = (!record[7].is_empty()).then(|| record[7].to_owned());
        let id = record[3].trim();
        let event = survey.events.get(id);
        let fields = judgments(&record, event).with_context(|| location.clone())?;
        match id {
            "?" => {
                ensure!(
                    !record[7].trim().is_empty(),
                    "{location}: explain the uncertain judgment in note"
                );
                uncertain.push(row);
            }
            "-" => {
                if survey
                    .intervals
                    .iter()
                    .any(|&[lo, hi]| lo <= row.second && row.second < hi)
                {
                    extra.push(row);
                } else {
                    unassessed.push(row);
                }
            }
            _ => {
                let event = event.with_context(|| {
                    format!("{location}: set event to a reviewed ID, '-' or '?'")
                })?;
                let [first, last] = event.start;
                let drift_seconds = row.second - row.second.clamp(first, last);
                let wrong = |group: &Option<Fields>| {
                    group
                        .iter()
                        .flatten()
                        .filter(|(key, _)| fields[*key] == "wrong")
                        .count()
                };
                wrong_names += wrong(&event.names);
                wrong_numbers += wrong(&event.numbers);
                groups.entry(id.into()).or_default().push(Match {
                    row,
                    drift_seconds,
                    fields,
                });
            }
        }
    }
    ensure!(
        sheet.next().is_none(),
        "worksheet is longer than timestamp file"
    );

    let mut matched = BTreeMap::new();
    let mut duplicates = Vec::new();
    for (id, mut group) in groups {
        // Choose the closest start, breaking ties by the original row order.
        let best = group
            .iter()
            .enumerate()
            .min_by_key(|(_, item)| item.drift_seconds.abs())
            .unwrap()
            .0;
        matched.insert(id.clone(), group.remove(best));
        for item in group {
            let mut duplicate = json!(item);
            duplicate["event"] = json!(id);
            duplicates.push(duplicate);
        }
    }
    let missed: Vec<_> = survey
        .events
        .keys()
        .filter(|key| !matched.contains_key(*key))
        .cloned()
        .collect();
    let outside_start_window = matched
        .values()
        .filter(|item| item.drift_seconds != 0)
        .count();
    let counts = [
        ("lines", lines),
        ("matched", matched.len()),
        ("missed", missed.len()),
        ("extra", extra.len()),
        ("duplicates", duplicates.len()),
        ("unassessed", unassessed.len()),
        ("uncertain", uncertain.len()),
        ("out_of_recording", out_of_recording),
        ("outside_start_window", outside_start_window),
        ("wrong_names", wrong_names),
        ("wrong_numbers", wrong_numbers),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value as i64))
    .collect();
    Ok(Score {
        counts,
        matched,
        missed,
        extra,
        duplicates,
        unassessed,
        uncertain,
    })
}

enum Comparison<'a> {
    Audio,
    Dictionary(&'a IndexMap<String, Event>),
    Revisions,
}

fn compare(before: &Score, after: &Score, kind: Comparison) -> Result<Value> {
    let old: BTreeSet<_> = before.matched.keys().collect();
    let new: BTreeSet<_> = after.matched.keys().collect();
    let common = old.intersection(&new).copied().collect::<Vec<_>>();
    let mut changes = BTreeMap::new();
    for (key, count) in &after.counts {
        let previous = before
            .counts
            .get(key)
            .with_context(|| format!("missing count {key}"))?;
        changes.insert(
            key,
            count
                .checked_sub(*previous)
                .context("invalid count change")?,
        );
    }
    let mut delta = json!({
        "gained": new.difference(&old).collect::<Vec<_>>(),
        "lost": old.difference(&new).collect::<Vec<_>>(),
        "common": common.len(),
        "count_changes": changes,
    });
    match kind {
        Comparison::Audio => {}
        Comparison::Dictionary(events) => {
            let mut corrected = vec![];
            let mut regressed = vec![];
            for id in common {
                for (field, expected) in events[id].spellings() {
                    let old = &before.matched[id].fields[field];
                    let new = &after.matched[id].fields[field];
                    let change = || json!({"event": id, "field": field, "expected": expected});
                    match (old.as_str(), new.as_str()) {
                        ("wrong", "correct") => corrected.push(change()),
                        ("correct", "wrong") => regressed.push(change()),
                        _ => {}
                    }
                }
            }
            delta["corrected_count"] = json!(corrected.len());
            delta["corrected"] = json!(corrected);
            delta["regressed_count"] = json!(regressed.len());
            delta["regressed"] = json!(regressed);
        }
        Comparison::Revisions => {
            let mut drift = BTreeMap::new();
            let mut entered = vec![];
            let mut left = vec![];
            for id in common {
                let old = before.matched[id].drift_seconds;
                let new = after.matched[id].drift_seconds;
                drift.insert(id, json!({"before": old, "after": new}));
                if old != 0 && new == 0 {
                    entered.push(id);
                }
                if old == 0 && new != 0 {
                    left.push(id);
                }
            }
            delta["drift_seconds"] = json!(drift);
            delta["entered_start_window"] = json!(entered);
            delta["left_start_window"] = json!(left);
        }
    }
    Ok(delta)
}

fn condition(audio: bool, dictionary: bool) -> String {
    let label = |enabled| if enabled { "on" } else { "off" };
    format!("audio_{}_dictionary_{}", label(audio), label(dictionary))
}

#[derive(Deserialize)]
struct Run {
    audio: bool,
    dictionary: bool,
    timestamps: PathBuf,
    review: PathBuf,
}

#[derive(Deserialize)]
struct Case {
    recording: String,
    split: String,
    duration_seconds: i64,
    blind: PathBuf,
    verified: Option<PathBuf>,
    original: Option<PathBuf>,
    reference_review: Option<PathBuf>,
    runs: Vec<Run>,
}

fn score_case(path: &Path) -> Result<Value> {
    let case: Case = read_json(path)?;
    let folder = path.parent().context("missing case folder")?;
    ensure!(
        !case.recording.trim().is_empty(),
        "recording must identify the title and recording"
    );
    ensure!(
        matches!(
            case.split.as_str(),
            "development" | "validation" | "holdout"
        ),
        "unknown dataset split"
    );
    let blind = read_json(&folder.join(case.blind))?;
    let verified = match case.verified {
        Some(path) if !path.as_os_str().is_empty() => read_json(&folder.join(path))?,
        _ => vec![],
    };
    let survey = Survey::new(case.duration_seconds, blind, verified)?;
    let mut used = BTreeSet::new();
    let mut evaluate = |timestamps: &Path, review: &Path| {
        let input = folder.join(timestamps);
        let path = input
            .canonicalize()
            .with_context(|| input.display().to_string())?;
        ensure!(
            used.insert(path),
            "each condition needs its own saved output"
        );
        score_lines(&input, &folder.join(review), &survey)
            .with_context(|| review.display().to_string())
    };
    let reference = match (&case.original, &case.reference_review) {
        (Some(input), Some(review)) => Some(evaluate(input, review)?),
        (None, None) if case.split == "holdout" => None,
        (None, None) => bail!("a development or validation recording needs an original sample"),
        _ => bail!("provide original and reference_review together"),
    };
    let mut runs = BTreeMap::new();
    for run in case.runs {
        let key = condition(run.audio, run.dictionary);
        ensure!(!runs.contains_key(&key), "repeated run {key}");
        runs.insert(key, evaluate(&run.timestamps, &run.review)?);
    }
    ensure!(!runs.is_empty(), "provide at least one generated run");
    let mut comparisons = BTreeMap::new();
    let mut missing = Vec::new();
    for fixed in [false, true] {
        for dictionary in [false, true] {
            let key = condition(fixed, dictionary);
            if !runs.contains_key(&key) {
                missing.push(key);
            }
        }
        for (off, on, kind) in [
            (
                condition(false, fixed),
                condition(true, fixed),
                Comparison::Audio,
            ),
            (
                condition(fixed, false),
                condition(fixed, true),
                Comparison::Dictionary(&survey.events),
            ),
        ] {
            if let (Some(before), Some(after)) = (runs.get(&off), runs.get(&on)) {
                comparisons.insert(format!("{off} -> {on}"), compare(before, after, kind)?);
            }
        }
    }
    let surveyed: i64 = survey.intervals.iter().map(|[lo, hi]| hi - lo).sum();
    Ok(json!({
        "recording": case.recording, "split": case.split, "duration_seconds": case.duration_seconds,
        "intervals": survey.intervals, "surveyed_seconds": surveyed, "events": survey.events,
        "original_file": case.original, "original_lines": reference.as_ref().map_or(0, |r| r.counts["lines"]),
        "reference": reference, "runs": runs, "missing_conditions": missing, "comparisons": comparisons,
    }))
}

fn score(paths: &[PathBuf]) -> Result<Value> {
    let mut recordings = Vec::new();
    let mut original_lines = 0;
    for path in paths {
        let result = score_case(path).with_context(|| path.display().to_string())?;
        ensure!(
            !recordings
                .iter()
                .any(|r: &Value| r["recording"] == result["recording"]),
            "recording supplied twice: {}",
            result["recording"]
        );
        original_lines += result["original_lines"].as_i64().unwrap();
        recordings.push(result);
    }
    Ok(json!({"original_lines": original_lines, "recordings": recordings}))
}

#[derive(Deserialize)]
struct Recording {
    recording: String,
    split: String,
    duration_seconds: i64,
    intervals: Vec<Span>,
    events: BTreeMap<String, Value>,
    runs: BTreeMap<String, Score>,
}

#[derive(Deserialize)]
struct Study {
    recordings: Vec<Recording>,
}

impl Study {
    fn by_title(self) -> Result<IndexMap<String, Recording>> {
        let mut records = IndexMap::new();
        for record in self.recordings {
            ensure!(
                records.insert(record.recording.clone(), record).is_none(),
                "duplicate recording title in score report"
            );
        }
        Ok(records)
    }
}

fn compare_revisions(before: Study, after: Study) -> Result<Value> {
    let old = before.by_title()?;
    let new = after.by_title()?;
    ensure!(
        !old.is_empty() && old.len() == new.len() && old.keys().all(|key| new.contains_key(key)),
        "recordings differ or are empty"
    );
    let mut results = Vec::new();
    for (title, previous) in old {
        let current = &new[&title];
        ensure!(
            previous.split == current.split
                && previous.duration_seconds == current.duration_seconds
                && previous.intervals == current.intervals,
            "{title}: split, duration or intervals differ between revisions"
        );
        ensure!(
            previous.events == current.events,
            "{title}: reference events differ between revisions"
        );
        let mut conditions = BTreeMap::new();
        for (label, run) in previous.runs {
            if let Some(other) = current.runs.get(&label) {
                conditions.insert(label, compare(&run, other, Comparison::Revisions)?);
            }
        }
        ensure!(
            !conditions.is_empty(),
            "{title}: no shared audio/dictionary condition"
        );
        results.push(json!({"recording": title, "event_count": previous.events.len(), "conditions": conditions}));
    }
    Ok(json!({"recordings": results}))
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next().context(USAGE)?;
    let paths = args.map(PathBuf::from).collect::<Vec<_>>();
    let mut out = io::stdout().lock();
    let report = match (command.to_str(), paths.as_slice()) {
        (Some("-h" | "--help"), []) => return Ok(writeln!(out, "{USAGE}")?),
        (Some("sheet"), [input]) => return sheet(input, out),
        (Some("score"), [_, ..]) => score(&paths)?,
        (Some("compare-revisions"), [before, after]) => {
            compare_revisions(read_json(before)?, read_json(after)?)?
        }
        _ => bail!(USAGE),
    };
    serde_json::to_writer_pretty(&mut out, &report)?;
    Ok(writeln!(out)?)
}

fn main() {
    if let Err(error) = run() {
        eprintln!("evaluate: {error:#}");
        std::process::exit(2);
    }
}

#[cfg(test)]
#[path = "evaluate/tests.rs"]
mod tests;
