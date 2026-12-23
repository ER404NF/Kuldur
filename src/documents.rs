//! Reading documents: PDF, Word, Excel, PowerPoint, CSV and plain text.
//!
//! Files come from anywhere, so every reader here has a size limit, runs on its
//! own thread with a time limit, and turns damage (including a panic inside a
//! parser) into an error message. Long documents are returned in parts; each
//! part says how to ask for the next one.

use std::{
    fs::File,
    io::{BufReader, Read, Seek},
    path::Path,
    time::Duration,
};

use calamine::{Data, Reader as _, Sheets};
use quick_xml::events::{BytesStart, Event};
use zip::ZipArchive;

const MB: u64 = 1024 * 1024;
/// Characters per part. The agent keeps 6000 characters of a tool result.
pub const PART: usize = 5000;
const MAX_FILE: u64 = 200 * MB;
const MAX_TEXT_FILE: u64 = 50 * MB;
/// One XML file inside a Word or PowerPoint file, unpacked.
const MAX_XML: u64 = 64 * MB;
/// Everything inside an Excel file, unpacked.
const MAX_WORKBOOK: u64 = 300 * MB;
/// One compressed stream inside a PDF, and all of them together, unpacked.
const MAX_PDF_STREAM: u64 = 256 * MB;
const MAX_PDF_TOTAL: u64 = 1024 * MB;
const MAX_ENTRIES: usize = 20_000;
const TIME_LIMIT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    Word,
    Slides,
    Sheet,
    Csv,
    Text,
    Image,
    Media,
}

/// Where to start reading. Page counts from 1 (page, slide or sheet).
#[derive(Debug, Clone, Default)]
pub struct Place {
    pub page: Option<usize>,
    pub sheet: Option<String>,
    pub from: usize,
}

#[derive(Debug, Default)]
pub struct Part {
    /// For example "PDF, 12 pages".
    pub about: String,
    pub text: String,
    /// The next page (from 1) and character to continue at.
    pub next: Option<(usize, usize)>,
    /// This page has no usable text layer: its number and a JPEG of it.
    pub scan: Option<Scan>,
}

#[derive(Debug)]
pub struct Scan {
    pub page: usize,
    pub jpeg: Vec<u8>,
    /// Nearby pages that do have text.
    pub text_pages: Vec<usize>,
}

/// Run a parser on its own thread: a crash or a hang becomes an error.
pub async fn guarded<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (done, wait) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("file-reader".into())
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let _ = done.send(work());
        })
        .map_err(|e| format!("could not start reading: {e}"))?;
    match tokio::time::timeout(limit, wait).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the file is damaged and could not be read".into()),
        Err(_) => Err("reading the file took too long, so it was stopped".into()),
    }
}

/// Read one part of a document.
pub async fn read(path: &Path, place: Place) -> Result<Part, String> {
    let path = path.to_path_buf();
    guarded(TIME_LIMIT, move || read_blocking(&path, &place)).await
}

fn size_of(path: &Path, limit: u64) -> Result<u64, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("could not open the file: {e}"))?;
    if meta.is_dir() {
        return Err("this is a folder; use list_dir".into());
    }
    if !meta.is_file() {
        return Err("this is not a regular file".into());
    }
    if meta.len() > limit {
        return Err(format!(
            "the file is too big to read ({} MB; the limit is {} MB)",
            meta.len() / MB,
            limit / MB
        ));
    }
    Ok(meta.len())
}

/// The first bytes of a file, for telling its type.
pub fn head(path: &Path) -> Result<Vec<u8>, String> {
    size_of(path, u64::MAX)?;
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut bytes))
        .map_err(|e| format!("could not open the file: {e}"))?;
    Ok(bytes)
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Tell the type of a file from its content, with the extension as a hint.
pub fn detect(path: &Path) -> Result<Kind, String> {
    let start = head(path)?;
    let ext = extension(path);
    if start.windows(5).take(1024).any(|w| w == b"%PDF-") {
        return Ok(Kind::Pdf);
    }
    if start.starts_with(b"PK\x03\x04") || start.starts_with(b"PK\x05\x06") {
        let zip = open_zip(path)?;
        let has = |name: &str| zip.index_for_name(name).is_some();
        return if has("word/document.xml") {
            Ok(Kind::Word)
        } else if has("ppt/presentation.xml") {
            Ok(Kind::Slides)
        } else if has("xl/workbook.xml") || has("xl/workbook.bin") || (ext == "ods" && has("content.xml")) {
            Ok(Kind::Sheet)
        } else {
            Err("this is a ZIP archive or a format Kuldur cannot read. Unpack it first and read the files inside".into())
        };
    }
    if start.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        return match ext.as_str() {
            "docx" | "pptx" | "xlsx" | "xlsm" => Err("this Office file is protected with a password; the owner must save a copy without one".into()),
            "doc" | "dot" => Err("this is the old Word format (.doc); save it as .docx or PDF first".into()),
            "ppt" | "pps" => Err("this is the old PowerPoint format (.ppt); save it as .pptx or PDF first".into()),
            _ => Ok(Kind::Sheet),
        };
    }
    if crate::media::is_picture(&start) {
        return Ok(Kind::Image);
    }
    if crate::media::is_media(&start) {
        return Ok(Kind::Media);
    }
    Ok(if matches!(ext.as_str(), "csv" | "tsv") { Kind::Csv } else { Kind::Text })
}

fn read_blocking(path: &Path, place: &Place) -> Result<Part, String> {
    match detect(path)? {
        Kind::Pdf => read_pdf(path, place),
        Kind::Word => read_word(path, place),
        Kind::Slides => read_slides(path, place),
        Kind::Sheet => read_sheet(path, place),
        Kind::Csv => read_csv(path, place),
        Kind::Text => read_text(path, place),
        Kind::Image => Err("this is a picture; use look_at_image".into()),
        Kind::Media => Err("this is a sound or video file; use watch_media".into()),
    }
}

// ------------------------------------------------------------ parts

struct Page {
    title: String,
    text: String,
    /// Repeated when a part starts in the middle of a table: its first row.
    lead: String,
}

/// Fill one part with whole pages; a page longer than a part is split at a line
/// end. `get(page, need)` may stop after `need` characters.
fn pack(
    count: usize,
    unit: &str,
    place: &Place,
    mut get: impl FnMut(usize, usize) -> Result<Page, String>,
) -> Result<Part, String> {
    if count == 0 {
        return Err("the file is empty".into());
    }
    let first = place.page.unwrap_or(1);
    if first == 0 || first > count {
        return Err(format!("there is no {unit} {first}; this file has {count}"));
    }
    let mut part = Part::default();
    let mut used = 0;
    let mut from = place.from;
    for number in first..=count {
        let room = PART.saturating_sub(used);
        let page = get(number, from.saturating_add(room).saturating_add(1))?;
        let rest: String = page.text.chars().skip(from).collect();
        if from > 0 && rest.is_empty() {
            return Err(format!("{unit} {number} ends before character {from}"));
        }
        let length = rest.chars().count();
        if used > 0 && length > room {
            part.next = Some((number, 0));
            break;
        }
        if count > 1 || !page.title.is_empty() {
            part.text.push_str(&format!("--- {unit} {number}{} ---\n", page.title));
        }
        if from > 0 && !page.lead.is_empty() {
            part.text.push_str(&format!("(first row again) {}\n", page.lead));
        }
        if length > room {
            let taken = cut(&rest, room);
            part.text.extend(rest.chars().take(taken));
            part.next = Some((number, from + taken));
            break;
        }
        part.text.push_str(if rest.trim().is_empty() { "(empty)" } else { &rest });
        if !part.text.ends_with('\n') {
            part.text.push('\n');
        }
        used += length + 40;
        from = 0;
        if number < count && used >= PART {
            part.next = Some((number + 1, 0));
            break;
        }
    }
    Ok(part)
}

/// How many characters to take so the text ends at a line or word end.
fn cut(text: &str, room: usize) -> usize {
    let mut line = 0;
    let mut word = 0;
    for (index, c) in text.chars().take(room).enumerate() {
        if c == '\n' {
            line = index + 1;
        }
        if c.is_whitespace() {
            word = index + 1;
        }
    }
    if line > room / 2 {
        line
    } else if word > room / 2 {
        word
    } else {
        room
    }
}

// ------------------------------------------------------------ text and CSV

/// Decode text in any common encoding. Binary data is an error.
pub fn decode(bytes: &[u8]) -> Result<(String, &'static str), String> {
    if let Some((encoding, skip)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = encoding.decode_without_bom_handling(&bytes[skip..]);
        return Ok((text.into_owned(), encoding.name()));
    }
    let sample = &bytes[..bytes.len().min(4096)];
    let zeros = |odd: usize| sample.iter().skip(odd).step_by(2).filter(|b| **b == 0).count();
    let (even, odd) = (zeros(0), zeros(1));
    if even + odd > 0 {
        // UTF-16 without a mark: Latin text has a zero in every other byte.
        let half = sample.len() / 2;
        let encoding = if odd * 10 > half * 4 && even * 20 < half {
            encoding_rs::UTF_16LE
        } else if even * 10 > half * 4 && odd * 20 < half {
            encoding_rs::UTF_16BE
        } else {
            return Err("this is not a text file or a document Kuldur can read".into());
        };
        let (text, _) = encoding.decode_without_bom_handling(bytes);
        return Ok((text.into_owned(), encoding.name()));
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok((text.to_string(), "UTF-8"));
    }
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(&bytes[..bytes.len().min(MB as usize)], true);
    let encoding = detector.guess(None, chardetng::Utf8Detection::Allow);
    let (text, _) = encoding.decode_without_bom_handling(bytes);
    let odd = text
        .chars()
        .take(4096)
        .filter(|c| *c == '\u{FFFD}' || (c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}')))
        .count();
    if odd * 20 > text.chars().take(4096).count() {
        return Err("this is not a text file or a document Kuldur can read".into());
    }
    Ok((text.into_owned(), encoding.name()))
}

fn load_text(path: &Path) -> Result<(String, &'static str), String> {
    size_of(path, MAX_TEXT_FILE)?;
    let bytes = std::fs::read(path).map_err(|e| format!("could not open the file: {e}"))?;
    let (text, encoding) = decode(&bytes)?;
    Ok((text.replace("\r\n", "\n"), encoding))
}

fn read_text(path: &Path, place: &Place) -> Result<Part, String> {
    let (text, encoding) = load_text(path)?;
    let (lines, chars) = (text.lines().count(), text.chars().count());
    let mut text = Some(text);
    let mut part = pack(1, "page", place, |_, _| {
        Ok(Page { title: String::new(), text: text.take().unwrap_or_default(), lead: String::new() })
    })?;
    part.about = format!("text, {lines} lines, {chars} characters, {encoding}");
    Ok(part)
}

fn read_csv(path: &Path, place: &Place) -> Result<Part, String> {
    let (text, encoding) = load_text(path)?;
    let sample: Vec<&str> = text.lines().take(10).collect();
    // The separator that appears most evenly: the highest smallest count per line.
    let delimiter = (*b",;\t|")
        .into_iter()
        .rev()
        .max_by_key(|d| {
            let counts = sample.iter().map(|l| l.bytes().filter(|b| b == d).count());
            (counts.clone().min().unwrap_or(0), counts.sum::<usize>())
        })
        .unwrap_or(b',');
    let reader = || {
        csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(delimiter)
            .from_reader(text.as_bytes())
    };
    let (mut rows, mut columns) = (0, 0);
    for record in reader().byte_records() {
        columns = columns.max(record.map_err(|e| format!("the CSV file is damaged: {e}"))?.len());
        rows += 1;
    }
    let mut part = pack(1, "page", place, |_, need| {
        let mut table = Table::new(need);
        for (index, record) in reader().records().enumerate() {
            let record = record.map_err(|e| format!("the CSV file is damaged: {e}"))?;
            for (column, value) in record.iter().enumerate() {
                table.cell(index as u32, column as u32, value);
            }
            if table.full() {
                break;
            }
        }
        Ok(table.page(String::new()))
    })?;
    part.about = format!("CSV table, {rows} rows, {columns} columns, {encoding}");
    Ok(part)
}

/// Builds "row number | cell | cell" lines and stops when enough is there.
struct Table {
    text: String,
    chars: usize,
    need: usize,
    row: Option<u32>,
    column: u32,
    lead: String,
}

impl Table {
    fn new(need: usize) -> Self {
        Self { text: String::new(), chars: 0, need, row: None, column: 0, lead: String::new() }
    }

    fn full(&self) -> bool {
        self.chars > self.need
    }

    fn push(&mut self, text: &str) {
        self.chars += text.chars().count();
        self.text.push_str(text);
    }

    fn cell(&mut self, row: u32, column: u32, value: &str) {
        if value.trim().is_empty() {
            return;
        }
        if self.row != Some(row) {
            if self.row.is_some() {
                if self.lead.is_empty() {
                    self.lead = self.text.chars().take(300).collect();
                }
                self.push("\n");
            }
            self.push(&format!("{}", u64::from(row) + 1));
            self.row = Some(row);
            self.column = 0;
        }
        let gap = column.saturating_sub(self.column);
        if gap > 8 {
            self.push(&format!(" | ... | [column {}] ", column_name(column)));
        } else {
            self.push(&" |".repeat(gap as usize + 1));
            self.push(" ");
        }
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        self.push(&value);
        self.column = column.saturating_add(1);
    }

    fn page(self, title: String) -> Page {
        Page { title, text: self.text, lead: self.lead }
    }
}

/// 0 is A, 26 is AA.
fn column_name(mut column: u32) -> String {
    let mut name = Vec::new();
    loop {
        name.push(b'A' + (column % 26) as u8);
        if column < 26 {
            break;
        }
        column = column / 26 - 1;
    }
    name.iter().rev().map(|b| *b as char).collect()
}

// ------------------------------------------------------------ Excel

fn read_sheet(path: &Path, place: &Place) -> Result<Part, String> {
    let damaged = |e: calamine::Error| format!("the spreadsheet could not be read: {e}");
    size_of(path, MAX_FILE)?;
    if head(path)?.starts_with(b"PK") {
        check_unpacked_size(path, MAX_WORKBOOK)?;
    } else {
        size_of(path, 64 * MB)?;
    }
    let mut book: Sheets<_> = calamine::open_workbook_auto(path).map_err(damaged)?;
    let names = book.sheet_names();
    let mut place = place.clone();
    if let Some(wanted) = &place.sheet {
        let found = names
            .iter()
            .position(|n| n == wanted)
            .or_else(|| names.iter().position(|n| n.eq_ignore_ascii_case(wanted.trim())));
        place.page = Some(1 + found.ok_or_else(|| format!("there is no sheet '{wanted}'. Sheets: {}", names.join(", ")))?);
    }
    let mut part = pack(names.len(), "sheet", &place, |number, need| {
        let name = &names[number - 1];
        let mut table = Table::new(need);
        if let Sheets::Xlsx(book) = &mut book {
            // Cell by cell: a sheet with one cell in the far corner stays small.
            match book.worksheet_cells_reader(name) {
                Ok(mut cells) => {
                    while let Some(cell) = cells.next_cell().map_err(|e| damaged(e.into()))? {
                        let (row, column) = cell.get_position();
                        table.cell(row, column, &cell_text(&Data::from(cell.get_value().clone())));
                        if table.full() {
                            break;
                        }
                    }
                }
                Err(calamine::XlsxError::NotAWorksheet(_)) => table.push("(a chart, no cells)"),
                Err(error) => return Err(damaged(error.into())),
            }
        } else {
            let range = book.worksheet_range(name).map_err(damaged)?;
            let (top, left) = range.start().unwrap_or_default();
            for (row, column, value) in range.used_cells() {
                table.cell(top + row as u32, left + column as u32, &cell_text(value));
                if table.full() {
                    break;
                }
            }
        }
        Ok(table.page(format!(": {name}")))
    })?;
    let shown: Vec<String> = names.iter().take(30).map(|n| n.chars().take(40).collect()).collect();
    part.about = format!("spreadsheet, {} sheets: {}", names.len(), shown.join(", "));
    Ok(part)
}

fn cell_text(value: &Data) -> String {
    match value {
        Data::DateTime(date) if date.is_datetime() => match date.as_datetime() {
            Some(time) => {
                let text = time.to_string();
                let text = text.split('.').next().unwrap_or_default();
                text.strip_suffix(" 00:00:00").unwrap_or(text).to_string()
            }
            None => value.to_string(),
        },
        // Hide binary noise such as 0.30000000000000004.
        Data::Float(number) if number.is_finite() && number.abs() < 1e15 => {
            let text = format!("{number:.10}");
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        }
        other => other.to_string(),
    }
}

// ------------------------------------------------------------ ZIP and XML

type Archive = ZipArchive<BufReader<File>>;

fn open_zip(path: &Path) -> Result<Archive, String> {
    size_of(path, MAX_FILE)?;
    let file = File::open(path).map_err(|e| format!("could not open the file: {e}"))?;
    let zip = ZipArchive::new(BufReader::new(file)).map_err(|e| format!("the file is damaged: {e}"))?;
    if zip.len() > MAX_ENTRIES {
        return Err("the file holds too many parts to be a normal document".into());
    }
    Ok(zip)
}

/// Unpack everything to nowhere and stop at the limit. The sizes written in a
/// ZIP can lie, so they are not used.
fn check_unpacked_size(path: &Path, limit: u64) -> Result<(), String> {
    let mut zip = open_zip(path)?;
    let mut total = 0;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|e| format!("the file is damaged: {e}"))?;
        total += std::io::copy(&mut entry.take(limit + 1 - total), &mut std::io::sink())
            .map_err(|e| format!("the file is damaged: {e}"))?;
        if total > limit {
            return Err(format!("the file unpacks to more than {} MB, so Kuldur will not open it", limit / MB));
        }
    }
    Ok(())
}

fn xml_from<R: Read + Seek>(zip: &mut ZipArchive<R>, name: &str) -> Result<Option<String>, String> {
    if zip.index_for_name(name).is_none() {
        return Ok(None);
    }
    let entry = zip.by_name(name).map_err(|e| format!("the file is damaged: {e}"))?;
    let mut bytes = Vec::new();
    entry
        .take(MAX_XML + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("the file is damaged: {e}"))?;
    if bytes.len() as u64 > MAX_XML {
        return Err(format!("the file unpacks to more than {} MB, so Kuldur will not open it", MAX_XML / MB));
    }
    decode(&bytes).map(|(text, _)| Some(text))
}

fn attribute(tag: &BytesStart<'_>, wanted: &str) -> Option<String> {
    tag.attributes().with_checks(false).flatten().find_map(|a| {
        (a.key.as_ref() == wanted).then(|| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_default())
    })
}

/// The text of a Word body or a PowerPoint slide: both use p, t, tbl, tr, tc.
fn office_text(xml: &str) -> Result<String, String> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = String::new();
    // Paragraphs can hold text boxes with paragraphs of their own.
    let mut paragraphs: Vec<(String, String)> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut cells: Vec<String> = Vec::new();
    let mut in_text = false;
    let mut skip = 0usize; // inside a duplicate (mc:Fallback)
    let mut properties = false;
    loop {
        let event = reader.read_event().map_err(|e| format!("the document is damaged: {e}"))?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Eof => break,
            Event::Start(tag) | Event::Empty(tag) => {
                let name = tag.local_name();
                let name = name.as_ref();
                if skip > 0 || name == "Fallback" {
                    skip += usize::from(!empty);
                    continue;
                }
                match name {
                    "pPr" => properties = !empty,
                    "pStyle" => {
                        let style = attribute(&tag, "w:val").unwrap_or_default().to_ascii_lowercase();
                        let level = style.strip_prefix("heading").and_then(|n| n.trim().parse::<usize>().ok());
                        let mark = match level {
                            Some(level) => format!("{} ", "#".repeat(level.clamp(1, 6))),
                            None if style == "title" => "# ".into(),
                            None => String::new(),
                        };
                        if let Some(last) = paragraphs.last_mut().filter(|_| !mark.is_empty()) {
                            last.0 = mark;
                        }
                    }
                    "numPr" => {
                        if let Some(last) = paragraphs.last_mut().filter(|p| p.0.is_empty()) {
                            last.0 = "- ".into();
                        }
                    }
                    _ if properties => {}
                    "p" if !empty => paragraphs.push(Default::default()),
                    "t" => in_text = !empty,
                    "tr" if !empty => rows.push(Vec::new()),
                    "tc" if !empty => cells.push(String::new()),
                    "tab" | "br" | "cr" => {
                        if let Some(last) = paragraphs.last_mut() {
                            last.1.push(if name == "tab" { '\t' } else { '\n' });
                        }
                    }
                    _ => {}
                }
            }
            Event::End(tag) => {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                match tag.local_name().as_ref() {
                    "pPr" => properties = false,
                    "t" => in_text = false,
                    "p" => {
                        let (mark, text) = paragraphs.pop().unwrap_or_default();
                        let target = cells.last_mut().unwrap_or(&mut out);
                        if !text.trim().is_empty() {
                            target.push_str(&mark);
                            target.push_str(text.trim_end());
                            target.push('\n');
                        }
                    }
                    "tc" => {
                        let cell = cells.pop().unwrap_or_default();
                        let cell = cell.split_whitespace().collect::<Vec<_>>().join(" ");
                        if let Some(row) = rows.last_mut() {
                            row.push(cell);
                        }
                    }
                    "tr" => {
                        let row = rows.pop().unwrap_or_default();
                        let target = cells.last_mut().unwrap_or(&mut out);
                        target.push_str(&format!("| {} |\n", row.join(" | ")));
                    }
                    _ => {}
                }
            }
            Event::Text(text) if in_text && skip == 0 => {
                if let Some(last) = paragraphs.last_mut() {
                    last.1.push_str(&text.xml10_content());
                }
            }
            Event::CData(text) if in_text && skip == 0 => {
                if let Some(last) = paragraphs.last_mut() {
                    last.1.push_str(&text.xml10_content());
                }
            }
            // Only the five standard names and character numbers: a document
            // cannot define its own, so nothing can grow without end.
            Event::GeneralRef(name) if in_text && skip == 0 => {
                let c = name.resolve_char_ref().ok().flatten().or(match &*name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ => None,
                });
                if let (Some(last), Some(c)) = (paragraphs.last_mut(), c) {
                    last.1.push(c);
                }
            }
            _ => {}
        }
    }
    if out.is_empty() && !paragraphs.is_empty() {
        return Err("the document is damaged: it ends too early".into());
    }
    Ok(out)
}

fn read_word(path: &Path, place: &Place) -> Result<Part, String> {
    let mut zip = open_zip(path)?;
    let body = xml_from(&mut zip, "word/document.xml")?.ok_or("the document has no text part")?;
    let mut text = office_text(&body)?;
    for (name, title) in [("word/footnotes.xml", "Footnotes"), ("word/endnotes.xml", "Endnotes"), ("word/comments.xml", "Comments")] {
        if let Some(xml) = xml_from(&mut zip, name)? {
            let notes = office_text(&xml)?;
            if !notes.trim().is_empty() {
                text.push_str(&format!("\n{title}:\n{notes}"));
            }
        }
    }
    let pictures = zip.file_names().flatten().filter(|n| n.starts_with("word/media/")).count();
    let (words, chars) = (text.split_whitespace().count(), text.chars().count());
    let mut text = Some(text);
    let mut part = pack(1, "page", place, |_, _| {
        Ok(Page { title: String::new(), text: text.take().unwrap_or_default(), lead: String::new() })
    })?;
    part.about = format!("Word document, {words} words, {chars} characters");
    if pictures > 0 {
        part.about.push_str(&format!(", {pictures} pictures (not shown here)"));
    }
    Ok(part)
}

/// Relationship id, target and type from a .rels file.
fn relations(xml: &str) -> Vec<(String, String, String)> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut found = Vec::new();
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Eof => break,
            Event::Start(tag) | Event::Empty(tag) if tag.local_name().as_ref() == "Relationship" => {
                let get = |name| attribute(&tag, name).unwrap_or_default();
                found.push((get("Id"), get("Target"), get("Type")));
            }
            _ => {}
        }
    }
    found
}

/// "../notesSlides/notesSlide1.xml" and "/ppt/slides/slide1.xml" as names in the ZIP.
fn inside_ppt(target: &str) -> String {
    match target.strip_prefix('/') {
        Some(full) => full.to_string(),
        None => format!("ppt/{}", target.trim_start_matches("../")),
    }
}

fn slide_files(zip: &mut Archive) -> Result<Vec<String>, String> {
    let show = xml_from(zip, "ppt/presentation.xml")?.unwrap_or_default();
    let links = xml_from(zip, "ppt/_rels/presentation.xml.rels")?.map(|x| relations(&x)).unwrap_or_default();
    let mut slides = Vec::new();
    let mut reader = quick_xml::Reader::from_str(&show);
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Eof => break,
            Event::Start(tag) | Event::Empty(tag) if tag.local_name().as_ref() == "sldId" => {
                let id = attribute(&tag, "r:id").unwrap_or_default();
                if let Some((_, target, _)) = links.iter().find(|l| l.0 == id) {
                    slides.push(inside_ppt(target));
                }
            }
            _ => {}
        }
    }
    slides.truncate(MAX_ENTRIES);
    if slides.is_empty() {
        // No usable order in the file: go by number.
        let number = |name: &str| -> Option<u32> {
            name.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse().ok()
        };
        slides = zip.file_names().flatten().map(|n| n.into_owned()).filter(|n| number(n).is_some()).collect();
        slides.sort_by_key(|n| number(n));
    }
    Ok(slides)
}

fn read_slides(path: &Path, place: &Place) -> Result<Part, String> {
    let mut zip = open_zip(path)?;
    let slides = slide_files(&mut zip)?;
    let mut part = pack(slides.len(), "slide", place, |number, _| {
        let name = &slides[number - 1];
        let xml = xml_from(&mut zip, name)?.ok_or_else(|| format!("slide {number} is missing from the file"))?;
        let mut text = office_text(&xml)?;
        let links = name.replacen("ppt/slides/", "ppt/slides/_rels/", 1) + ".rels";
        let links = xml_from(&mut zip, &links)?.map(|x| relations(&x)).unwrap_or_default();
        if let Some((_, target, _)) = links.iter().find(|l| l.2.ends_with("/notesSlide"))
            && let Some(xml) = xml_from(&mut zip, &inside_ppt(target))?
        {
            let notes = office_text(&xml)?;
            if !notes.trim().is_empty() {
                text.push_str(&format!("Speaker notes:\n{notes}"));
            }
        }
        let pictures = links.iter().filter(|l| l.2.ends_with("/image")).count();
        if pictures > 0 {
            text.push_str(&format!("({pictures} pictures on this slide, not shown here)\n"));
        }
        Ok(Page { title: String::new(), text, lead: String::new() })
    })?;
    part.about = format!("PowerPoint, {} slides", slides.len());
    Ok(part)
}

// ------------------------------------------------------------ PDF

fn read_pdf(path: &Path, place: &Place) -> Result<Part, String> {
    use hayro::hayro_syntax::{LoadPdfError, Pdf};

    size_of(path, MAX_FILE)?;
    let bytes = std::fs::read(path).map_err(|e| format!("could not open the file: {e}"))?;
    check_pdf_streams(&bytes)?;
    let pdf = Pdf::new(bytes).map_err(|e| match e {
        LoadPdfError::Decryption(_) => "this PDF is protected with a password; the owner must save a copy without one".to_string(),
        LoadPdfError::Invalid => "the PDF is damaged and could not be opened".to_string(),
    })?;
    let count = pdf.pages().len();
    let about = format!("PDF, {count} pages");
    let cache = hayro::RenderCache::new();
    let mut scan = None;
    let mut part = pack(count, "page", place, |number, _| {
        let page = &pdf.pages()[number - 1];
        let text = pdf_text(&pdf, page);
        if text.needs_eyes {
            if number == place.page.unwrap_or(1) {
                scan = Some(number);
            }
            // Longer than any part, so packing stops before this page.
            return Ok(Page { title: String::new(), text: "?".repeat(PART + 1), lead: String::new() });
        }
        Ok(Page { title: String::new(), text: text.text, lead: String::new() })
    })?;
    if let Some(number) = scan {
        part.text.clear();
        part.next = (number < count).then_some((number + 1, 0));
        let text_pages = (1..=count.min(40)).filter(|n| !pdf_text(&pdf, &pdf.pages()[n - 1]).text.trim().is_empty()).collect();
        let jpeg = pdf_picture(&pdf.pages()[number - 1], &cache)?;
        part.scan = Some(Scan { page: number, jpeg, text_pages });
    }
    part.about = about;
    Ok(part)
}

/// PDF streams are compressed one by one. Unpack each to nowhere first, so a
/// small file cannot fill the memory once the real reader opens it.
fn check_pdf_streams(bytes: &[u8]) -> Result<(), String> {
    let start = regex::bytes::Regex::new(r"stream\r?\n").map_err(|e| e.to_string())?;
    let mut total = 0;
    let mut at = 0;
    while let Some(found) = start.find_at(bytes, at) {
        at = found.end();
        let data = &bytes[at..];
        let zlib = data.len() > 2 && data[0] & 0x0f == 8 && (u16::from(data[0]) << 8 | u16::from(data[1])) % 31 == 0;
        if !zlib {
            continue;
        }
        let mut unpack = flate2::bufread::ZlibDecoder::new(data);
        let mut limited = (&mut unpack).take(MAX_PDF_STREAM + 1);
        // A damaged stream just ends early; the reader copes with it.
        let mut buffer = [0u8; 64 * 1024];
        let mut size = 0u64;
        while let Ok(n) = limited.read(&mut buffer) {
            if n == 0 {
                break;
            }
            size += n as u64;
        }
        total += size;
        if size > MAX_PDF_STREAM || total > MAX_PDF_TOTAL {
            return Err("the PDF unpacks to far more data than a normal document, so Kuldur will not open it".into());
        }
        at += (unpack.total_in() as usize).min(data.len());
    }
    Ok(())
}

struct PdfText {
    text: String,
    /// No usable text, but something is drawn there.
    needs_eyes: bool,
}

fn pdf_text<'a>(pdf: &'a hayro::hayro_syntax::Pdf, page: &'a hayro::hayro_syntax::page::Page<'a>) -> PdfText {
    use hayro::hayro_interpret::{Context, InterpreterCache, InterpreterSettings, interpret_page};

    let (width, height) = page.render_dimensions();
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        hayro::kurbo::Rect::new(0.0, 0.0, width.into(), height.into()),
        &cache,
        pdf.xref(),
        InterpreterSettings::default(),
    );
    let mut collector = Collector::default();
    interpret_page(page, &mut context, &mut collector);
    let readable = collector.text.chars().filter(|c| !c.is_whitespace()).count();
    let lost = collector.unknown > readable;
    PdfText {
        needs_eyes: (readable < 3 && collector.images > 0) || (lost && collector.unknown > 3),
        text: if lost { String::new() } else { collector.text },
    }
}

/// Collects glyphs in drawing order and puts spaces and line ends back from
/// their positions, because many PDFs do not store them.
#[derive(Default)]
struct Collector {
    text: String,
    images: usize,
    unknown: usize,
    /// End point, writing direction and font size of the last glyph.
    last: Option<(hayro::kurbo::Point, hayro::kurbo::Vec2, f64)>,
}

use hayro::hayro_interpret::TransformExt as _;

impl Collector {
    fn place(&mut self, start: hayro::kurbo::Point, end: hayro::kurbo::Point, size: f64) {
        let along = end - start;
        let direction = if along.hypot() > 1e-6 { along.normalize() } else { hayro::kurbo::Vec2::new(1.0, 0.0) };
        if let Some((from, line, before)) = self.last {
            let move_ = start - from;
            let size = size.max(before).max(0.1);
            let forward = move_.dot(line) / size;
            let down = move_.cross(line).abs() / size;
            if down > 0.6 || line.dot(direction) < 0.9 {
                self.text.push_str(if down > 2.0 { "\n\n" } else { "\n" });
            } else if forward < -0.5 || forward > 1.5 {
                self.text.push_str("  ");
            } else if forward > 0.18 && !self.text.ends_with(char::is_whitespace) {
                self.text.push(' ');
            }
        }
        self.last = Some((end, direction, size));
    }
}

impl hayro::hayro_interpret::Device<'_> for Collector {
    fn draw_glyph_run(
        &mut self,
        run: &hayro::hayro_interpret::font::GlyphRun<'_, '_>,
        props: hayro::hayro_interpret::DrawProps<'_>,
        _: &hayro::hayro_interpret::DrawMode,
    ) {
        use hayro::{
            hayro_interpret::{font::Glyph, hayro_cmap::BfString},
            kurbo::Point,
        };
        if self.text.len() > 4 * MB as usize {
            return;
        }
        for glyph in run.glyphs() {
            let transform = props.transform * glyph.transform();
            let advance = match &**glyph {
                Glyph::Outline(outline) => outline.advance_width(),
                Glyph::Type3(drawn) => drawn.advance_width(),
            };
            let start = transform * Point::ZERO;
            let end = transform * Point::new(advance.unwrap_or(500.0).into(), 0.0);
            let size = (transform * Point::new(0.0, 1000.0) - start).hypot();
            if !(start.is_finite() && end.is_finite() && size.is_finite()) {
                continue;
            }
            self.place(start, end, size);
            match glyph.as_unicode() {
                Some(BfString::Char(c)) if c != '\u{FFFD}' && (!c.is_control() || c.is_whitespace()) => self.text.push(c),
                Some(BfString::String(s)) => self.text.push_str(&s),
                _ => self.unknown += 1,
            }
        }
    }
    fn draw_image(&mut self, _: hayro::hayro_interpret::Image<'_, '_>, _: hayro::hayro_interpret::ImageDrawProps<'_>) {
        self.images += 1;
    }
    fn draw_path(&mut self, _: &hayro::kurbo::BezPath, _: hayro::hayro_interpret::DrawProps<'_>, _: &hayro::hayro_interpret::DrawMode) {}
    fn push_clip_path(&mut self, _: &hayro::hayro_interpret::ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<hayro::hayro_interpret::SoftMask<'_>>, _: hayro::hayro_interpret::BlendMode, _: bool, _: bool) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// Draw a page as a JPEG for the vision model.
fn pdf_picture<'a>(page: &'a hayro::hayro_syntax::page::Page<'a>, cache: &hayro::RenderCache<'a>) -> Result<Vec<u8>, String> {
    use hayro::vello_cpu::{color::palette::css::WHITE, peniko::ImageAlphaType};

    let (width, height) = page.render_dimensions();
    let long = width.max(height);
    if !(long.is_finite() && width >= 1.0 && height >= 1.0) {
        return Err("the PDF page has no usable size".into());
    }
    let scale = 1600.0 / long;
    let pixmap = hayro::render(
        page,
        cache,
        &hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE },
    );
    let (width, height) = (pixmap.width().into(), pixmap.height().into());
    let pixels = pixmap.take_rgba8(ImageAlphaType::Alpha);
    let picture = image::RgbaImage::from_raw(width, height, pixels).ok_or("the PDF page could not be drawn")?;
    crate::media::to_jpeg(image::DynamicImage::ImageRgba8(picture))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{io::Write, path::PathBuf};
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;

    fn save(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn zipped(files: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, text) in files {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    async fn all(path: &Path) -> Part {
        read(path, Place::default()).await.unwrap()
    }

    async fn error(path: &Path) -> String {
        read(path, Place::default()).await.unwrap_err()
    }

    fn at(page: usize, from: usize) -> Place {
        Place { page: Some(page), sheet: None, from }
    }

    /// A PDF with one content stream per page and optional extra objects.
    pub(crate) fn pdf(pages: &[&str], resources: &str, extra: &[Vec<u8>]) -> Vec<u8> {
        let first = 3 + extra.len();
        let mut objects: Vec<Vec<u8>> = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()];
        let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", first + i * 2)).collect();
        objects.push(format!("<< /Type /Pages /Count {} /Kids [{}] >>", pages.len(), kids.join(" ")).into_bytes());
        objects.extend(extra.iter().cloned());
        for (i, content) in pages.iter().enumerate() {
            objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << {resources} >> /Contents {} 0 R >>", first + i * 2 + 1).into_bytes());
            objects.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes());
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n", i + 1).bytes());
            out.extend(object);
            out.extend(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for offset in offsets {
            out.extend(format!("{offset:010} 00000 n \n").bytes());
        }
        out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
        out
    }

    const FONT: &str = "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>";

    fn deflated(bytes: impl Read) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::ZlibEncoder::new(bytes, flate2::Compression::best()).read_to_end(&mut out).unwrap();
        out
    }

    fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut out = format!("<< {dict} /Filter /FlateDecode /Length {} >>\nstream\n", data.len()).into_bytes();
        out.extend(data);
        out.extend(b"\nendstream");
        out
    }

    #[tokio::test]
    async fn pdf_text_by_page() {
        let dir = TempDir::new().unwrap();
        // The second line has no space characters, only gaps, like TeX output.
        let one = "BT /F1 12 Tf 72 720 Td (First page title) Tj 0 -14 Td [(Two) -300 (words)] TJ 0 -60 Td (New paragraph) Tj ET";
        let two = "BT /F1 12 Tf 72 720 Td (Second page) Tj ET";
        let path = save(&dir, "a.bin", &pdf(&[one, two], FONT, &[]));
        let part = all(&path).await;
        assert_eq!(part.about, "PDF, 2 pages");
        assert_eq!(part.text, "--- page 1 ---\nFirst page title\nTwo words\n\nNew paragraph\n--- page 2 ---\nSecond page\n");
        assert!(part.next.is_none() && part.scan.is_none());
        let part = read(&path, at(2, 0)).await.unwrap();
        assert!(part.text.contains("Second page") && !part.text.contains("First"));
        assert!(read(&path, at(3, 0)).await.unwrap_err().contains("this file has 2"));
        assert!(read(&path, at(0, 0)).await.is_err());
    }

    #[tokio::test]
    async fn scanned_pdf_pages_become_pictures() {
        let dir = TempDir::new().unwrap();
        let image = stream("/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8", &deflated(&[255u8, 0, 0].repeat(4)[..]));
        let resources = format!("{FONT} /XObject << /Im1 3 0 R >>");
        let scan = "q 612 0 0 792 0 0 cm /Im1 Do Q";
        let words = "BT /F1 12 Tf 72 720 Td (Readable text) Tj ET";
        let path = save(&dir, "scan.pdf", &pdf(&[words, scan, words], &resources, &[image]));
        let part = all(&path).await;
        assert!(part.text.contains("Readable") && part.scan.is_none());
        assert_eq!(part.next, Some((2, 0)));
        let part = read(&path, at(2, 0)).await.unwrap();
        let scan = part.scan.unwrap();
        assert_eq!((scan.page, part.next), (2, Some((3, 0))));
        assert_eq!(scan.text_pages, [1, 3]);
        let drawn = image::load_from_memory(&scan.jpeg).unwrap().to_rgb8();
        assert!((1590..=1600).contains(&drawn.height()), "{}", drawn.height());
        let middle = drawn.get_pixel(drawn.width() / 2, 800);
        assert!(middle[0] > 240 && middle[1] < 15, "{middle:?}");
    }

    #[tokio::test]
    async fn bad_pdfs_are_errors() {
        let dir = TempDir::new().unwrap();
        assert!(error(&save(&dir, "a.pdf", b"%PDF-1.7\nnothing useful")).await.contains("damaged"));
        let good = pdf(&["BT /F1 12 Tf 72 720 Td (Hello) Tj ET"], FONT, &[]);
        // Cut and scrambled files may still be readable; they must not crash.
        for cut in (0..good.len()).step_by(37) {
            let _ = read(&save(&dir, "cut.pdf", &good[..cut]), Place::default()).await;
            let mut scrambled = good.clone();
            scrambled[cut] ^= 0x15;
            let _ = read(&save(&dir, "odd.pdf", &scrambled), Place::default()).await;
        }
        let bomb = stream("", &deflated(std::io::repeat(b' ').take(MAX_PDF_STREAM + 10)));
        assert!(bomb.len() < 1024 * 1024);
        assert!(error(&save(&dir, "bomb.pdf", &pdf(&["q Q"], "", &[bomb]))).await.contains("unpacks to far more"));
    }

    const WORD: &str = r#"<w:document xmlns:w="w" xmlns:mc="mc"><w:body>
        <w:p><w:pPr><w:pStyle w:val="Heading1"/><w:tabs><w:tab w:val="left"/></w:tabs></w:pPr><w:r><w:t>Plan</w:t></w:r></w:p>
        <w:p><w:r><w:t xml:space="preserve">Costs &amp; </w:t></w:r><w:r><w:t>gains&#33;</w:t><w:tab/><w:t>end</w:t></w:r><w:del><w:r><w:delText>gone</w:delText></w:r></w:del></w:p>
        <w:p><w:pPr><w:numPr/></w:pPr><w:r><w:t>item</w:t></w:r></w:p>
        <mc:AlternateContent><mc:Fallback><w:p><w:r><w:t>twice</w:t></w:r></w:p></mc:Fallback></mc:AlternateContent>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        </w:body></w:document>"#;

    #[tokio::test]
    async fn word_documents() {
        let dir = TempDir::new().unwrap();
        let notes = r#"<w:footnotes><w:footnote><w:p><w:r><w:t>See page 9</w:t></w:r></w:p></w:footnote></w:footnotes>"#;
        let path = save(&dir, "a.docx", &zipped(&[("word/document.xml", WORD), ("word/footnotes.xml", notes), ("word/media/image1.png", "x")]));
        let part = all(&path).await;
        assert_eq!(part.text, "# Plan\nCosts & gains!\tend\n- item\n| a | b |\n\nFootnotes:\nSee page 9\n");
        assert!(part.about.starts_with("Word document") && part.about.contains("1 pictures"));
        let broken = save(&dir, "b.docx", &zipped(&[("word/document.xml", "<w:document><w:p><w:r></w:p>")]));
        assert!(error(&broken).await.contains("damaged"));
        let early = save(&dir, "c.docx", &zipped(&[("word/document.xml", "<w:document><w:p><w:r><w:t>half")]));
        assert!(error(&early).await.contains("damaged"));
        let whole = zipped(&[("word/document.xml", WORD)]);
        assert!(error(&save(&dir, "d.docx", &whole[..whole.len() / 2])).await.contains("damaged"));
        assert!(error(&save(&dir, "e.zip", &zipped(&[("hello.txt", "x")]))).await.contains("ZIP"));
    }

    #[tokio::test]
    async fn slides_in_show_order_with_notes() {
        let dir = TempDir::new().unwrap();
        let slide = |text: &str| format!("<p:sld><p:sp><p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp></p:sld>");
        let (one, two) = (slide("Opening"), slide("Closing"));
        let notes = slide("Smile");
        let path = save(&dir, "a.pptx", &zipped(&[
            ("ppt/presentation.xml", r#"<p:presentation><p:sldIdLst><p:sldId id="1" r:id="rId2"/><p:sldId id="2" r:id="rId1"/></p:sldIdLst></p:presentation>"#),
            ("ppt/_rels/presentation.xml.rels", r#"<Relationships><Relationship Id="rId1" Type="t/slide" Target="slides/slide1.xml"/><Relationship Id="rId2" Type="t/slide" Target="/ppt/slides/slide2.xml"/></Relationships>"#),
            ("ppt/slides/slide1.xml", &two),
            ("ppt/slides/slide2.xml", &one),
            ("ppt/slides/_rels/slide2.xml.rels", r#"<Relationships><Relationship Id="a" Type="t/notesSlide" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#),
            ("ppt/notesSlides/notesSlide1.xml", &notes),
        ]));
        let part = all(&path).await;
        assert_eq!(part.about, "PowerPoint, 2 slides");
        assert_eq!(part.text, "--- slide 1 ---\nOpening\nSpeaker notes:\nSmile\n--- slide 2 ---\nClosing\n");
        assert_eq!(read(&path, at(2, 0)).await.unwrap().text, "--- slide 2 ---\nClosing\n");
    }

    fn workbook(sheets: &[(&str, &str)]) -> Vec<u8> {
        let list: String = sheets.iter().enumerate().map(|(i, (name, _))| format!(r#"<sheet name="{name}" sheetId="{0}" r:id="rId{0}"/>"#, i + 1)).collect();
        let links: String = (1..=sheets.len()).map(|i| format!(r#"<Relationship Id="rId{i}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{i}.xml"/>"#)).collect();
        let main = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
        let mut files = vec![
            ("_rels/.rels".to_string(), r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.to_string()),
            ("xl/workbook.xml".into(), format!("<workbook {main}><sheets>{list}</sheets></workbook>")),
            ("xl/_rels/workbook.xml.rels".into(), format!(r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{links}</Relationships>"#)),
            ("xl/styles.xml".into(), format!(r#"<styleSheet {main}><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14"/></cellXfs></styleSheet>"#)),
        ];
        for (i, (_, data)) in sheets.iter().enumerate() {
            files.push((format!("xl/worksheets/sheet{}.xml", i + 1), format!("<worksheet {main}><sheetData>{data}</sheetData></worksheet>")));
        }
        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        zipped(&files)
    }

    #[tokio::test]
    async fn excel_by_sheet() {
        let dir = TempDir::new().unwrap();
        let sales = r#"<row r="1"><c r="A1" t="inlineStr"><is><t>Day</t></is></c><c r="B1" t="inlineStr"><is><t>Sum</t></is></c></row>
            <row r="3"><c r="A3" s="1"><v>46023</v></c><c r="B3"><v>0.30000000000000004</v></c><c r="D3" t="b"><v>1</v></c></row>"#;
        // One cell in the far corner: a full grid would need billions of cells.
        let far = r#"<row r="1048576"><c r="XFD1048576"><v>7</v></c></row>"#;
        let path = save(&dir, "a.xlsx", &workbook(&[("Sales", sales), ("Far", far)]));
        let part = all(&path).await;
        assert_eq!(part.about, "spreadsheet, 2 sheets: Sales, Far");
        assert_eq!(part.text, "--- sheet 1: Sales ---\n1 | Day | Sum\n3 | 2026-01-01 | 0.3 | | true\n--- sheet 2: Far ---\n1048576 | ... | [column XFD] 7\n");
        let by_name = Place { sheet: Some("far".into()), ..Place::default() };
        assert!(!read(&path, by_name).await.unwrap().text.contains("Sales"));
        let missing = Place { sheet: Some("Nope".into()), ..Place::default() };
        assert!(read(&path, missing).await.unwrap_err().contains("Sales, Far"));
        assert!(error(&save(&dir, "b.xlsx", &workbook(&[("X", "<row><c></row>")]))).await.contains("could not be read"));
        assert_eq!(["A", "Z", "AA", "XFD"], [0, 25, 26, 16383].map(column_name).each_ref().map(String::as_str));
    }

    #[tokio::test]
    async fn opendocument_sheets() {
        let dir = TempDir::new().unwrap();
        let content = r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="One"><table:table-row><table:table-cell office:value-type="string"><text:p>Hi</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="5"><text:p>5</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let path = save(&dir, "a.ods", &zipped(&[
            ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
            ("META-INF/manifest.xml", "<manifest/>"),
            ("content.xml", content),
        ]));
        assert_eq!(all(&path).await.text, "--- sheet 1: One ---\n1 | Hi | 5\n");
    }

    #[tokio::test]
    async fn zip_bombs_are_refused() {
        let dir = TempDir::new().unwrap();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("word/document.xml", SimpleFileOptions::default()).unwrap();
        std::io::copy(&mut std::io::repeat(b' ').take(MAX_XML + 1), &mut zip).unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        assert!(bytes.len() < 1024 * 1024);
        let path = save(&dir, "bomb.docx", &bytes);
        assert!(error(&path).await.contains("unpacks to more than 64 MB"));
        assert!(check_unpacked_size(&path, 10 * MB).unwrap_err().contains("10 MB"));
        assert!(check_unpacked_size(&path, 65 * MB).is_ok());
    }

    #[tokio::test]
    async fn csv_with_quotes_and_other_separators() {
        let dir = TempDir::new().unwrap();
        let part = all(&save(&dir, "a.csv", b"name;note\r\nAnna;\"one; two\r\nthree\"\r\nBo;\r\n")).await;
        assert_eq!(part.about, "CSV table, 3 rows, 2 columns, UTF-8");
        assert_eq!(part.text, "1 | name | note\n2 | Anna | one; two three\n3 | Bo\n");
        let rows: String = std::iter::once("id,value\n".to_string()).chain((0..2000).map(|i| format!("{i},v{i}\n"))).collect();
        let path = save(&dir, "long.csv", rows.as_bytes());
        // Following "next" to the end gives every row exactly once.
        let mut place = Place::default();
        let mut seen = String::new();
        loop {
            let part = read(&path, place.clone()).await.unwrap();
            assert!(part.text.chars().count() < PART + 400);
            assert_eq!(place.from > 0, part.text.starts_with("(first row again) 1 | id | value\n"));
            seen.extend(part.text.split_inclusive('\n').filter(|l| !l.starts_with('(')));
            let Some((page, from)) = part.next else { break };
            place = at(page, from);
        }
        assert_eq!(seen.lines().count(), 2001);
        assert!(seen.ends_with("2001 | 1999 | v1999\n"));
    }

    #[tokio::test]
    async fn text_in_common_encodings() {
        let dir = TempDir::new().unwrap();
        let text = "Größe: naïve café – ćma\n";
        let utf16 = |big: bool, mark: bool| -> Vec<u8> {
            let units = mark.then_some(0xFEFF).into_iter().chain(text.encode_utf16());
            units.flat_map(|u: u16| if big { u.to_be_bytes() } else { u.to_le_bytes() }).collect()
        };
        let mut with_mark = b"\xEF\xBB\xBF".to_vec();
        with_mark.extend(text.bytes());
        for (name, bytes) in [("utf8.md", text.as_bytes().to_vec()), ("mark.txt", with_mark), ("le.txt", utf16(false, true)), ("be.txt", utf16(true, true)), ("bare.txt", utf16(false, false)), ("bare-be.txt", utf16(true, false))] {
            assert_eq!(all(&save(&dir, name, &bytes)).await.text, text, "{name}");
        }
        let (old, _, _) = encoding_rs::WINDOWS_1252.encode("Das ist eine schöne Straße für Fußgänger.\n");
        assert_eq!(all(&save(&dir, "old.txt", &old)).await.text, "Das ist eine schöne Straße für Fußgänger.\n");
        let (russian, _, _) = encoding_rs::WINDOWS_1251.encode("Привет, это обычный русский текст для проверки.\n");
        assert!(all(&save(&dir, "ru.txt", &russian)).await.text.starts_with("Привет, это"));
    }

    #[tokio::test]
    async fn long_text_continues_where_it_stopped() {
        let dir = TempDir::new().unwrap();
        for text in ["wörter und mehr\n".repeat(900), "x".repeat(12_345), "word ".repeat(3000)] {
            let path = save(&dir, "long.txt", text.as_bytes());
            let mut place = Place::default();
            let mut seen = String::new();
            loop {
                let part = read(&path, place.clone()).await.unwrap();
                seen.push_str(&part.text);
                let Some((page, from)) = part.next else { break };
                place = at(page, from);
            }
            assert_eq!(seen.trim_end(), text.trim_end());
            assert!(read(&path, at(1, 1_000_000)).await.unwrap_err().contains("ends before"));
        }
    }

    #[tokio::test]
    async fn other_files_get_clear_errors() {
        let dir = TempDir::new().unwrap();
        assert_eq!(all(&save(&dir, "empty.txt", b"")).await.text, "(empty)\n");
        assert!(error(&save(&dir, "a.exe", b"MZ\x90\0\x03\0\0\0\x04\0\0\0\xff\xff\0\0\xb8\0\0\0")).await.contains("not a text file"));
        assert!(error(&save(&dir, "a.png", b"\x89PNG\r\n\x1a\n....")).await.contains("look_at_image"));
        assert!(error(&save(&dir, "a.mp3", b"ID3\x04......")).await.contains("watch_media"));
        let old = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1 rest";
        assert!(error(&save(&dir, "a.doc", old)).await.contains("old Word"));
        assert!(error(&save(&dir, "a.xlsx", old)).await.contains("password"));
        assert!(error(&save(&dir, "a.xls", old)).await.contains("could not be read"));
        assert!(error(&dir.path().join("missing.txt")).await.contains("could not open"));
        assert!(error(dir.path()).await.contains("folder"));
        // A sparse file: the size is checked before anything is read.
        let huge = dir.path().join("huge.txt");
        std::fs::File::create(&huge).unwrap().set_len(MAX_TEXT_FILE + 1).unwrap();
        assert!(error(&huge).await.contains("too big"));
    }

    #[tokio::test]
    async fn crashes_and_hangs_become_errors() {
        let crash = guarded::<()>(TIME_LIMIT, || panic!("a parser failed (expected in this test)")).await;
        assert!(crash.unwrap_err().contains("damaged"));
        let hang = guarded(Duration::from_millis(20), || {
            std::thread::sleep(Duration::from_millis(300));
            Ok(())
        });
        assert!(hang.await.unwrap_err().contains("too long"));
    }
}
