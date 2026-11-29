//! Ground the roles in a line of dialogue in its speaker label and actual words.
use super::*;

// A repeated sentence ending after different predicates is not a personal
// name. Keep true vocatives such as 「ありがとう、ミラ！」 distinct.
fn ending_stems<'a>(ocr: &'a str, name: &str) -> BTreeSet<&'a str> {
    if !(2..=6).contains(&name.chars().count())
        || !name.chars().all(|c| matches!(c, 'ァ'..='ヺ' | 'ー'))
    {
        return BTreeSet::new();
    }
    let mut stems = BTreeSet::new();
    for (i, _) in ocr.match_indices(name) {
        let tail = &ocr[i + name.len()..];
        if tail
            .chars()
            .next()
            .is_some_and(|c| !"。！？!?」』…\n".contains(c))
        {
            continue;
        }
        let stem = ocr[..i]
            .rsplit([' ', '　', '\n', '、', '「', '。', '！', '？'])
            .next()
            .unwrap_or_default();
        if stem.ends_with(['る', 'た', 'だ', 'い', 'れ', 'す', 'う']) {
            stems.insert(stem);
        }
    }
    stems
}

fn thanks_roles(heading: &str) -> Option<(&str, &str)> {
    let (speaker, rest) = heading.split_once('が')?;
    let (recipient, action) = rest.split_once('に')?;
    if !["感謝", "礼を", "お礼"]
        .iter()
        .any(|v| action.starts_with(v))
    {
        return None;
    }
    Some((speaker, recipient))
}

fn named_speaker(own: &str, speaker: &str) -> bool {
    own.lines().any(|s| {
        s.trim()
            .strip_prefix(speaker)
            .is_some_and(|s| s.is_empty() || s.starts_with(char::is_whitespace))
    })
}

fn addressee(e: &Event) -> Option<(&str, &str, String)> {
    let (speaker, recipient) = thanks_roles(&e.heading)?;
    let own = Evidence::new(e.seen, &e.ocr, "").ocr;
    (named_speaker(&own, speaker)
        && (own.contains("感謝") || own.contains('礼'))
        && ending_stems(&own, recipient).len() >= 2)
        .then_some((speaker, recipient, own))
}

fn pair(s: &str, speaker: &str) -> Option<String> {
    let (a, b) = s.trim().split_once('・')?;
    let other = if a == speaker {
        b
    } else if b == speaker {
        a
    } else {
        return None;
    };
    ((2..=16).contains(&other.chars().count())
        && other.chars().all(char::is_alphanumeric)
        && other != speaker)
        .then(|| other.to_owned())
}

// An inverted heading can assign a sentence ending to the speaker and put
// the actual nameplate in the recipient slot. Recover the on-screen utterance.
fn inverted(e: &Event) -> Option<(&str, &str, String)> {
    let (ending, speaker) = thanks_roles(&e.heading)?;
    let own = Evidence::new(e.seen, &e.ocr, "").ocr;
    if !named_speaker(&own, speaker) {
        return None;
    }
    let stem = ending_stems(&own, ending).into_iter().find(|s| {
        s.chars().count() <= 20
            && (s.contains("感謝") || s.contains('礼') || s.ends_with("ありがとう"))
    })?;
    Some((speaker, ending, format!("{stem}{ending}")))
}

fn direct_call<'a>(text: &'a str, previous: &str, speaker: &str, ending: &str) -> Option<&'a str> {
    if !named_speaker(previous, speaker) {
        return None;
    }
    let called: BTreeSet<_> = text
        .split_whitespace()
        .filter_map(|word| {
            let name = word.strip_suffix(['！', '!'])?;
            ((2..=16).contains(&name.chars().count())
                && name != speaker
                && name != ending
                && name.chars().all(|c| matches!(c, 'ァ'..='ヺ' | 'ー'))
                && previous
                    .split_whitespace()
                    .any(|s| s.strip_suffix(['！', '!']) == Some(name)))
            .then_some(name)
        })
        .collect();
    let mut names = called.into_iter();
    let name = names.next()?;
    names.next().is_none().then_some(name)
}

fn correct_inverted(e: &mut Event, a: &Analyzer<'_>, video: &Path) -> Result<()> {
    let Some((speaker, ending, quote)) = inverted(e) else {
        return Ok(());
    };
    let previous = e.seen.saturating_sub(1);
    let frames = speech::frames::sample(video, vec![previous, e.seen])?;
    let Some(frame) = frames.get(&e.seen) else {
        return Ok(());
    };
    let image = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
    let Ok(label) = read_panel(&image, [215, 718, 450, 791], 3, a.ocr_command) else {
        return Ok(());
    };
    let Ok(words) = read_panel(&image, [80, 700, 900, 980], 1, a.ocr_command) else {
        return Ok(());
    };
    if label.trim() != speaker || !compact(&words).contains(&quote) {
        return Ok(());
    }
    let (target, reason) = if previous < e.seen
        && let Some(previous_frame) = frames.get(&previous)
        && let Ok(image) =
            image::load_from_memory_with_format(&previous_frame.jpeg, ImageFormat::Jpeg)
        && let Ok(earlier_words) = read_panel(&image, [80, 700, 900, 980], 1, a.ocr_command)
        && let Some(name) = direct_call(&words, &earlier_words, speaker, ending)
    {
        let path = save(a.dir, previous_frame)?;
        (
            format!("{name}に"),
            format!(
                "呼びかけ「{name}！」は{previous}秒（{path}）と{}秒に表示",
                e.seen
            ),
        )
    } else {
        (String::new(), "呼びかけ先の名前を省略".into())
    };
    // The next subtitle is a separate line. Describe what the speaker actually
    // says at this proof instead of asserting a subsequent physical action.
    let heading = format!("{speaker}が{target}「{quote}」と伝える");
    let basis = format!(
        "{}秒の話者欄は「{speaker}」。台詞「{quote}」の文末は「{ending}」。{reason}",
        e.seen
    );
    e.heading = heading;
    e.basis = basis;
    e.ocr.push_str(&format!("\n{} {}", e.seen, words.trim()));
    Ok(())
}

// The closest preceding participant must also appear with the current
// speaker later. A third participant between those turns makes the addressee ambiguous.
fn conversation_pair<'a>(
    labels: &'a BTreeMap<u64, String>,
    speaker: &str,
    seen: u64,
) -> Option<(&'a str, u64, u64)> {
    let (&solo, name) = labels
        .range(..seen)
        .rev()
        .find(|(_, s)| s.as_str() != speaker)?;
    if name.contains('・') {
        return None;
    }
    let (&joint, label) = labels
        .range(seen.saturating_add(1)..)
        .find(|(_, s)| s.as_str() != speaker && *s != name)?;
    (pair(label, speaker).as_deref() == Some(name)).then_some((name, solo, joint))
}

pub(super) fn verify(
    e: &mut Event,
    a: &Analyzer<'_>,
    video: &Path,
    previous: u64,
    next: u64,
) -> Result<()> {
    let Some((speaker, recipient, own)) = addressee(e) else {
        return correct_inverted(e, a, video);
    };
    let (speaker, recipient) = (speaker.to_owned(), recipient.to_owned());
    static ADDRESSED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:お前|そなた|あなた|君|きみ)の([\p{Han}]{2,8})").unwrap());
    let mut confirmed = None;
    let start = e.seen.saturating_sub(10).max(previous.saturating_add(1));
    let end = e.seen.saturating_add(8).min(next.saturating_sub(1));
    let frames = speech::frames::sample(video, (start..=end).collect())?;
    let mut labels = BTreeMap::new();
    for (&second, frame) in &frames {
        let image = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)?;
        let Ok(label) = read_panel(&image, [215, 718, 450, 791], 3, a.ocr_command) else {
            break;
        };
        let label = label.trim();
        if (2..=33).contains(&label.chars().count())
            && japanese(label)
            && label.chars().all(|c| c.is_alphanumeric() || c == '・')
        {
            labels.insert(second, label.to_owned());
        }
    }
    // A real name may follow a predicate without a written comma. Preserve a
    // named participant even when the dialogue resembles a sentence ending.
    if labels
        .values()
        .any(|label| label.split('・').any(|name| name == recipient))
    {
        return Ok(());
    }
    if let Some(captures) = ADDRESSED.captures(&compact(&own)) {
        let topic = &captures[1];
        if let Some((name, solo, joint)) = conversation_pair(&labels, &speaker, e.seen)
            && let Ok(picture) =
                image::load_from_memory_with_format(&frames[&solo].jpeg, ImageFormat::Jpeg)
            && let Ok(reply) = read_panel(&picture, [125, 650, 825, 975], 2, a.ocr_command)
            && compact(&reply).contains(topic)
            && compact(&reply).contains(&speaker)
        {
            let solo_image = save(a.dir, &frames[&solo])?;
            let joint_image = save(a.dir, &frames[&joint])?;
            confirmed = Some((
                name.to_owned(),
                format!(
                    "{solo}秒の「{name}」の台詞（{solo_image}）が「{speaker}」「{topic}」に言及し、{joint}秒に両者の連名（{joint_image}）を確認"
                ),
            ));
        }
    }
    let (target, reason) = match confirmed {
        Some((name, reason)) => (format!("{name}に"), reason),
        None => (String::new(), "相手の名前を省略".into()),
    };
    e.heading = e.heading.replacen(
        &format!("{speaker}が{recipient}に"),
        &format!("{speaker}が{target}"),
        1,
    );
    let onset = e
        .basis
        .split('。')
        .find(|s| e.start < e.seen && s.starts_with(&format!("{}秒に", e.start)))
        .map(|s| format!("。{s}"))
        .unwrap_or_default();
    e.basis = format!(
        "{}秒の話者欄は「{speaker}」。礼を述べる台詞の「{recipient}」は異なる文末で繰り返す語尾。{reason}{onset}",
        e.seen
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spelling::tests::event;
    #[test]
    fn grammatical_endings_and_vocatives_do_not_identify_a_recipient() {
        let mut e = event(
            "ミリがポラに感謝する",
            "20 ミリ 感謝してるポラ。お前の演奏もよかったポラ！",
        );
        assert!(addressee(&e).is_some());
        e.ocr = "20 ミリ ありがとう、ポラ！ 助かった、ポラ。".into();
        assert!(addressee(&e).is_none());
        e.ocr = "20 ミリ 感謝してるポラ。感謝してるポラ。".into();
        assert!(addressee(&e).is_none());
        e.ocr = "20 別人 感謝してるポラ。演奏もよかったポラ！".into();
        assert!(addressee(&e).is_none());
    }

    #[test]
    fn a_third_participant_breaks_a_dialogue_pair() {
        let mut labels: BTreeMap<_, _> =
            [(15, "ハル"), (19, "ミリ"), (20, "ミリ"), (24, "ミリ・ハル")]
                .map(|(t, s)| (t, s.to_owned()))
                .into_iter()
                .collect();
        assert_eq!(
            conversation_pair(&labels, "ミリ", 20),
            Some(("ハル", 15, 24))
        );
        labels.insert(18, "アオ".into());
        assert!(conversation_pair(&labels, "ミリ", 20).is_none());
        labels.remove(&18);
        labels.insert(22, "アオ".into());
        assert!(conversation_pair(&labels, "ミリ", 20).is_none());
        labels.remove(&22);
        labels.insert(24, "ミリ・ハル・アオ".into());
        assert!(conversation_pair(&labels, "ミリ", 20).is_none());
    }
    #[test]
    fn inverted_roles_require_a_named_speaker_and_an_independently_visible_vocative() {
        let mut e = event(
            "ポラがアサに感謝する",
            "19 アサ ミナ！
20 アサ 礼はまたさせてくれポラ！",
        );
        assert_eq!(
            inverted(&e),
            Some(("アサ", "ポラ", "礼はまたさせてくれポラ".to_owned()))
        );
        assert_eq!(
            direct_call(
                "アサ ミナ！ 礼はまたさせてくれポラ！",
                "アサ ミナ！",
                "アサ",
                "ポラ"
            ),
            Some("ミナ")
        );
        assert!(direct_call("ミナ！", "アサ そうか！", "アサ", "ポラ").is_none());
        assert!(direct_call("ミナ！ ミオ！", "アサ ミオ！ ミナ！", "アサ", "ポラ").is_none());
        assert!(direct_call("ミナ！", "別人 ミナ！", "アサ", "ポラ").is_none());
        e.ocr = "20 ポラ ありがとう、アサ！".into();
        assert!(inverted(&e).is_none());
    }
}
