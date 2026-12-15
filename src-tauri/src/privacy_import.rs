//! Локальный импорт выгрузки Apple Privacy (`privacy.apple.com` → «Данные Apple Media Services»):
//! `Store Free Transaction History.csv`, `Store Transaction History.csv` или весь `.zip`-архив.
//! Чтение и разбор идут строго локально в Rust, без отправки файлов по сети.
use crate::errors::AppError;
use crate::history::{Found, MAX_ITEMS, clean_date, clean_name, valid_id};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

fn err(detail: impl Into<String>) -> AppError {
    AppError::Unknown {
        detail: format!("privacy import: {}", detail.into()),
    }
}

/// Дата из CSV: ISO `YYYY-MM-DD...`, `MM/DD/YYYY` (US-формат Apple) или `DD.MM.YYYY`.
pub fn parse_privacy_date(raw: &str) -> Option<String> {
    let s = raw.trim();
    if let Some(d) = clean_date(s) {
        return Some(d);
    }
    let date_token = s.split([' ', 'T']).next()?.trim();
    if let Some((m, rest)) = date_token.split_once('/')
        && let Some((d, y)) = rest.split_once('/')
        && let (Ok(mm), Ok(dd), Ok(yy)) = (m.parse::<u8>(), d.parse::<u8>(), y.parse::<u16>())
    {
        return clean_date(&format!("{yy:04}-{mm:02}-{dd:02}"));
    }
    if let Some((d, rest)) = date_token.split_once('.')
        && let Some((m, y)) = rest.split_once('.')
        && let (Ok(dd), Ok(mm), Ok(yy)) = (d.parse::<u8>(), m.parse::<u8>(), y.parse::<u16>())
    {
        return clean_date(&format!("{yy:04}-{mm:02}-{dd:02}"));
    }
    None
}

/// Минимальный RFC 4180 CSV-разбор с поддержкой кавычек `""`, переводов строк внутри поля и `;`.
fn split_csv_records(text: &str, delim: char) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut in_quotes = false;

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            in_quotes = true;
        } else if c == delim {
            row.push(std::mem::take(&mut field));
        } else if c == '\r' || c == '\n' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            if row.iter().any(|cell| !cell.trim().is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        if row.iter().any(|cell| !cell.trim().is_empty()) {
            rows.push(row);
        }
    }
    rows
}

fn detect_delimiter(text: &str) -> char {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let first_line = text.lines().next().unwrap_or("");
    let commas = split_csv_records(first_line, ',')
        .first()
        .map_or(0, Vec::len);
    let semis = split_csv_records(first_line, ';')
        .first()
        .map_or(0, Vec::len);
    if semis > commas && commas <= 1 {
        ';'
    } else {
        ','
    }
}

fn is_non_ios_app_kind(kind_raw: &str) -> bool {
    let low = kind_raw.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    const SKIP: &[&str] = &[
        "in-app",
        "in app",
        "subscription",
        "song",
        "music",
        "album",
        "movie",
        "film",
        "book",
        "audiobook",
        "podcast",
        "ringtone",
        "tone",
        "tv ",
        "tv show",
        "tv episode",
        "icloud",
        "mac app",
        "macos",
        "applecare",
        "gift",
    ];
    low == "tv" || SKIP.iter().any(|s| low.contains(s))
}

fn header_index(headers: &[String], candidates: &[&str]) -> Option<usize> {
    headers
        .iter()
        .position(|h| candidates.contains(&h.trim().to_ascii_lowercase().as_str()))
}

fn merge_into(out: &mut Vec<Found>, index: &mut HashMap<i64, usize>, items: Vec<Found>) {
    for item in items {
        if let Some(&pos) = index.get(&item.id) {
            let slot = &mut out[pos];
            if slot.name.is_none() && item.name.is_some() {
                slot.name = item.name;
            }
            if let Some(new_d) = item.date
                && slot.date.as_deref().is_none_or(|cur| new_d.as_str() > cur)
            {
                slot.date = Some(new_d);
            }
            continue;
        }
        if out.len() >= MAX_ITEMS {
            break;
        }
        index.insert(item.id, out.len());
        out.push(item);
    }
}

/// Разбор одного CSV (UTF-8) выгрузки Apple Privacy в список найденных приложений iPhone.
pub fn parse_csv(text: &str) -> Vec<Found> {
    let delim = detect_delimiter(text);
    let mut rows = split_csv_records(text, delim).into_iter();
    let Some(header) = rows.next() else {
        return vec![];
    };
    let Some(id_col) = header_index(
        &header,
        &[
            "item reference number",
            "adam id",
            "adam_id",
            "adamid",
            "app id",
            "app_id",
            "track id",
            "track_id",
        ],
    ) else {
        return vec![];
    };
    let name_col = header_index(
        &header,
        &[
            "content name",
            "item title",
            "title",
            "app name",
            "name",
            "item description",
        ],
    );
    let kind_cols: Vec<usize> = header
        .iter()
        .enumerate()
        .filter_map(|(i, h)| {
            let low = h.trim().to_ascii_lowercase();
            let is_kind = matches!(
                low.as_str(),
                "content type"
                    | "media type"
                    | "product type"
                    | "line item type"
                    | "lineitemtype"
                    | "type"
                    | "item description"
            );
            (is_kind && Some(i) != name_col).then_some(i)
        })
        .collect();
    let date_col = header_index(
        &header,
        &[
            "purchase date",
            "transaction date",
            "item purchased date",
            "order date",
            "created date",
            "date",
        ],
    );

    let mut out = Vec::new();
    let mut by_id = HashMap::new();
    for row in rows {
        let Some(raw_id) = row.get(id_col).map(|s| s.trim()) else {
            continue;
        };
        let Some(id) = valid_id(raw_id) else {
            continue;
        };
        if kind_cols
            .iter()
            .filter_map(|&kc| row.get(kc))
            .any(|kind| is_non_ios_app_kind(kind))
        {
            continue;
        }
        let name = name_col
            .and_then(|nc| row.get(nc))
            .and_then(|s| clean_name(s));
        let date = date_col
            .and_then(|dc| row.get(dc))
            .and_then(|s| parse_privacy_date(s));
        merge_into(&mut out, &mut by_id, vec![Found { id, name, date }]);
        if out.len() >= MAX_ITEMS {
            break;
        }
    }
    out
}

fn read_limited(mut r: impl Read, max_bytes: u64, context: &str) -> Result<Vec<u8>, AppError> {
    let mut buf = Vec::new();
    r.by_ref()
        .take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| err(format!("{context}: {e}")))?;
    if buf.len() as u64 > max_bytes {
        return Err(err(format!(
            "{context}: файл больше {} МБ",
            max_bytes / (1024 * 1024)
        )));
    }
    Ok(buf)
}

fn is_priority_csv(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.contains("transaction")
        || low.contains("purchase")
        || low.contains("free")
        || low.contains("store")
}

/// Читает локальный `.csv` или `.zip` из выгрузки `privacy.apple.com`.
pub fn parse_path(path: &Path) -> Result<Vec<Found>, AppError> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let file = File::open(path).map_err(|e| err(format!("не удалось открыть файл: {e}")))?;

    if ext != "zip" {
        let bytes = read_limited(file, MAX_FILE_BYTES, "csv")?;
        let text = String::from_utf8_lossy(&bytes);
        return Ok(parse_csv(&text));
    }

    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| err(format!("битый zip-архив: {e}")))?;
    let mut entries: Vec<(bool, usize)> = Vec::new();
    for i in 0..archive.len() {
        let Ok(f) = archive.by_index(i) else {
            continue;
        };
        if !f.is_file() {
            continue;
        }
        let Ok(name) = f.name() else {
            continue;
        };
        let name = name.into_owned();
        if name.starts_with("__MACOSX/")
            || name
                .rsplit('/')
                .next()
                .is_some_and(|base| base.starts_with('.'))
            || !name.to_ascii_lowercase().ends_with(".csv")
        {
            continue;
        }
        entries.push((!is_priority_csv(&name), i));
    }
    entries.sort_unstable();

    let mut out = Vec::new();
    let mut by_id = HashMap::new();
    let mut total_read: u64 = 0;
    for (_, idx) in entries {
        let f = archive
            .by_index(idx)
            .map_err(|e| err(format!("zip entry {idx}: {e}")))?;
        let budget = MAX_TOTAL_BYTES
            .saturating_sub(total_read)
            .min(MAX_FILE_BYTES);
        if budget == 0 {
            break;
        }
        let bytes = read_limited(f, budget, "zip csv")?;
        total_read += bytes.len() as u64;
        let text = String::from_utf8_lossy(&bytes);
        merge_into(&mut out, &mut by_id, parse_csv(&text));
        if out.len() >= MAX_ITEMS {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_apple_free_transaction_csv_with_quotes_bom_and_dates() {
        let csv = concat!(
            "\u{FEFF}Content Name,Item Description,Item Reference Number,Purchase Date,Content Type\n",
            "\"Авито: объявления, работа\",iOS App,417281773,04/14/2022,Software\n",
            "\"Звук (\"\"СберЗвук\"\")\",Free Download,833449999,2021-11-05T10:20:30Z,App\n",
            "\"Spotify Premium\",Monthly Plan,111222333,2023-01-01,Subscription\n",
            "\"Favorite Song\",Single,222333444,2020-05-05,Song\n",
            "\"Офис для Mac\",macOS App,333444555,2022-02-02,Mac App\n",
            "\"Bad ID\",App,123,2022-02-02,App\n",
            "\"Авито: дубль\",iOS App,417281773,15.08.2023,Software\n",
        );
        let got = parse_csv(csv);
        assert_eq!(
            got,
            vec![
                Found {
                    id: 417281773,
                    name: Some("Авито: объявления, работа".into()),
                    date: Some("2023-08-15".into()),
                },
                Found {
                    id: 833449999,
                    name: Some("Звук (\"СберЗвук\")".into()),
                    date: Some("2021-11-05".into()),
                },
            ]
        );
    }

    #[test]
    fn parses_semicolon_csv_and_ignores_unrelated_csv() {
        let semicolon = "Title;Adam Id;Date\nPatrolKit;6769063290;2026-10-01\n";
        assert_eq!(
            parse_csv(semicolon),
            vec![Found {
                id: 6769063290,
                name: Some("PatrolKit".into()),
                date: Some("2026-10-01".into()),
            }]
        );
        assert!(parse_csv("Account,Country\nuser,RU\n").is_empty());
    }

    #[test]
    fn parses_privacy_zip_archive_with_priority_and_macosx_skip() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("Apple_Media_Services.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("__MACOSX/._Store Free Transaction History.csv", opts)
                .unwrap();
            zw.write_all(b"Adam Id,Title\n999999999,Trash\n").unwrap();
            zw.start_file("Apple_Media_Services/Other.csv", opts)
                .unwrap();
            zw.write_all(b"Col1,Col2\n1,2\n").unwrap();
            zw.start_file(
                "Apple_Media_Services/Stores Activity/Store Free Transaction History.csv",
                opts,
            )
            .unwrap();
            zw.write_all(
                "Content Name,Item Reference Number,Transaction Date\n\"Сила Звука\",6744154094,2024-03-10\n"
                    .as_bytes(),
            )
            .unwrap();
            zw.finish().unwrap();
        }
        let got = parse_path(&zip_path).unwrap();
        assert_eq!(
            got,
            vec![Found {
                id: 6744154094,
                name: Some("Сила Звука".into()),
                date: Some("2024-03-10".into()),
            }]
        );
    }
}
