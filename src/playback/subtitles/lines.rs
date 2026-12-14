//! A bounded transcript for manual synchronization. mpv still decodes and
//! renders the original subtitle so that language and styling stay intact.
#[derive(Debug, PartialEq)]
pub(crate) struct Line {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

fn seconds(value: &str) -> Option<f64> {
    let mut units = value.trim().rsplit(':');
    let sec = units.next()?.replace(',', ".").parse::<f64>().ok()?;
    let min = units.next()?.parse::<u32>().ok()?;
    let hour = units.next().unwrap_or("0").parse::<u32>().ok()?;
    if units.next().is_some() || !(0.0..60.0).contains(&sec) || min >= 60 || hour > 24 {
        return None;
    }
    Some(f64::from(hour * 3600 + min * 60) + sec)
}

fn text(contents: &str) -> String {
    let mut tag = None;
    contents
        .chars()
        .filter(|&c| match (tag, c) {
            (Some(close), _) if close == c => {
                tag = None;
                false
            }
            (Some(_), _) => false,
            (None, '<') => {
                tag = Some('>');
                false
            }
            (None, '{') => {
                tag = Some('}');
                false
            }
            _ => true,
        })
        .take(768)
        .collect::<String>()
        .replace("\\N", " ")
        .replace("\\n", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub(super) fn parse(data: &[u8]) -> Vec<Line> {
    let raw = String::from_utf8_lossy(data);
    let mut lines = raw.trim_start_matches('\u{feff}').lines();
    let mut transcript = Vec::new();
    while let Some(line) = lines.next() {
        let (start, end, body) = if let Some((a, b)) = line.split_once("-->") {
            let stop = b.split_ascii_whitespace().next().unwrap_or("");
            let mut body = String::new();
            for phrase in lines.by_ref().take_while(|s| !s.trim().is_empty()) {
                if body.len() < 3072 {
                    if !body.is_empty() {
                        body.push(' ');
                    }
                    body.extend(phrase.chars().take(768));
                }
            }
            (seconds(a), seconds(stop), body)
        } else if let Some(entry) = line.strip_prefix("Dialogue:") {
            let mut fields = entry.splitn(10, ',').skip(1);
            let (Some(a), Some(b), Some(words)) = (fields.next(), fields.next(), fields.nth(6))
            else {
                continue;
            };
            (seconds(a), seconds(b), words.chars().take(768).collect())
        } else {
            continue;
        };
        if let (Some(start), Some(end)) = (start, end)
            && end > start
        {
            let text = text(body.trim());
            if !text.trim().is_empty() {
                transcript.push(Line { start, end, text });
            }
        }
        if transcript.len() >= 20_000 {
            break;
        }
    }
    transcript.sort_by(|a, b| a.start.total_cmp(&b.start));
    transcript
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extracts_subrip_webvtt_and_ass_without_styling() {
        let text=b"\xef\xbb\xbfWEBVTT\r\n\r\n00:09.400 --> 00:11.150 align:start\r\n<b>Last</b>\r\n\r\n1\n00:00:01,120 --> 00:00:04,002\nFirst\npart\n\nDialogue: 0,0:00:05.01,0:00:06.30,Default,,0,0,0,,{\\i1}Second,\\Npart\n";
        let lines = parse(text);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].start, 1.12);
        assert_eq!(lines[0].text, "First part");
        assert_eq!(lines[1].text, "Second, part");
        assert_eq!(lines[2].text, "Last");
        assert_eq!(lines[2].end, 11.15);
    }
    #[test]
    fn drops_invalid_ranges_and_caps_long_lines() {
        let s="00:59.000 --> 00:30.000\nReverse\n\n00:NaN --> 00:30.000\nNaN\n\n00:01.000 --> 00:02.000\n".to_owned()+&"火".repeat(30_000);
        let lines = parse(s.as_bytes());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text.chars().count(), 768);
    }
}
