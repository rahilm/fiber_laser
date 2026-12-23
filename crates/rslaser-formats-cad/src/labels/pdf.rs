//! Raw `%PDF-1.4` ticket generator (Helvetica / Helvetica-Bold + WinAnsi encoding).

pub const MM: f64 = 72.0 / 25.4;

const HELV: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
const BOLD_FACTOR: f64 = 1.07;

fn cp1252_byte(ch: char) -> u8 {
    let cp = ch as u32;
    if cp <= 0x7F || (0xA0..=0xFF).contains(&cp) {
        return cp as u8;
    }
    match ch {
        '\u{20AC}' => 0x80,
        '\u{201A}' => 0x82,
        '\u{0192}' => 0x83,
        '\u{201E}' => 0x84,
        '\u{2026}' => 0x85,
        '\u{2020}' => 0x86,
        '\u{2021}' => 0x87,
        '\u{02C6}' => 0x88,
        '\u{2030}' => 0x89,
        '\u{0160}' => 0x8A,
        '\u{2039}' => 0x8B,
        '\u{0152}' => 0x8C,
        '\u{017D}' => 0x8E,
        '\u{2018}' => 0x91,
        '\u{2019}' => 0x92,
        '\u{201C}' => 0x93,
        '\u{201D}' => 0x94,
        '\u{2022}' => 0x95,
        '\u{2013}' => 0x96,
        '\u{2014}' => 0x97,
        '\u{02DC}' => 0x98,
        '\u{2122}' => 0x99,
        '\u{0161}' => 0x9A,
        '\u{203A}' => 0x9B,
        '\u{0153}' => 0x9C,
        '\u{017E}' => 0x9E,
        '\u{0178}' => 0x9F,
        _ => b'?',
    }
}

pub fn winansi(text: &str) -> Vec<u8> {
    text.chars().map(cp1252_byte).collect()
}

pub fn text_width(text: &str, size_pt: f64, bold: bool) -> f64 {
    let mut w: i64 = 0;
    for ch in text.chars() {
        let o = ch as u32;
        if (32..=126).contains(&o) {
            w += HELV[(o - 32) as usize] as i64;
        } else {
            w += 556;
        }
    }
    let base = (w as f64) / 1000.0 * size_pt / MM;
    if bold { base * BOLD_FACTOR } else { base }
}

pub fn fit_text_bold(text: &str, max_width_pt: f64, size_pt: f64, bold: bool) -> String {
    if text_width(text, size_pt, bold) <= max_width_pt {
        return text.to_string();
    }
    let mut cur: Vec<char> = text.chars().collect();
    while !cur.is_empty() {
        let candidate: String = cur.iter().collect::<String>() + "...";
        if text_width(&candidate, size_pt, bold) <= max_width_pt {
            return candidate;
        }
        cur.pop();
    }
    String::new()
}

pub fn fit_text(text: &str, max_width_pt: f64, size_pt: f64) -> String {
    fit_text_bold(text, max_width_pt, size_pt, false)
}

fn pdf_escape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'(' => out.extend_from_slice(b"\\("),
            b')' => out.extend_from_slice(b"\\)"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\n' => out.extend_from_slice(b"\\n"),
            _ => out.push(b),
        }
    }
    out
}

/// Format float matching Python `f"{v:.3f}".rstrip("0").rstrip(".")` (ties-to-even).
fn fmt_num(v: f64) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    let scaled = (v * 1000.0).round_ties_even();
    let fixed = scaled / 1000.0;
    let s = format!("{fixed:.3}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone)]
pub struct PdfPage {
    pub width_mm: f64,
    pub height_mm: f64,
    pub ops: Vec<String>,
}

impl PdfPage {
    fn x_pt(&self, x_mm: f64) -> String {
        fmt_num(x_mm * MM)
    }

    fn y_pt(&self, y_mm: f64) -> String {
        fmt_num((self.height_mm - y_mm) * MM)
    }

    pub fn text(&mut self, x_mm: f64, y_mm: f64, text: &str, size_pt: f64, bold: bool) {
        if text.is_empty() {
            return;
        }
        let font = if bold { "F2" } else { "F1" };
        let escaped = pdf_escape(&winansi(text));
        let raw: String = escaped.into_iter().map(|b| b as char).collect();
        self.ops.push(format!(
            "BT /{font} {} Tf {} {} Td ({raw}) Tj ET",
            fmt_num(size_pt),
            self.x_pt(x_mm),
            self.y_pt(y_mm)
        ));
    }

    pub fn rect(&mut self, x_mm: f64, y_mm: f64, w_mm: f64, h_mm: f64, width_mm: f64) {
        let r = format!(
            "{} {} {} {} re",
            self.x_pt(x_mm),
            self.y_pt(y_mm + h_mm),
            fmt_num(w_mm * MM),
            fmt_num(h_mm * MM)
        );
        self.ops.push(format!("{} w {r} S", fmt_num(width_mm * MM)));
    }

    pub fn rect_filled(&mut self, x_mm: f64, y_mm: f64, w_mm: f64, h_mm: f64) {
        let r = format!(
            "{} {} {} {} re f",
            self.x_pt(x_mm),
            self.y_pt(y_mm + h_mm),
            fmt_num(w_mm * MM),
            fmt_num(h_mm * MM)
        );
        self.ops.push(r);
    }

    pub fn qr(&mut self, x_mm: f64, y_mm: f64, size_mm: f64, matrix: &[Vec<bool>]) -> f64 {
        let n = matrix.len();
        if n == 0 {
            return 0.0;
        }
        let cell = size_mm / (n as f64);
        self.ops.push("% qr".to_string());
        for (r, row) in matrix.iter().enumerate() {
            let mut c = 0usize;
            while c < n {
                if row[c] {
                    let c0 = c;
                    while c < n && row[c] {
                        c += 1;
                    }
                    self.rect_filled(
                        x_mm + (c0 as f64) * cell,
                        y_mm + (r as f64) * cell,
                        ((c - c0) as f64) * cell,
                        cell,
                    );
                } else {
                    c += 1;
                }
            }
        }
        self.ops.push("% /qr".to_string());
        cell
    }

    fn content_bytes(&self) -> Vec<u8> {
        let mut s = self.ops.join("\n");
        s.push('\n');
        s.chars().map(|c| c as u8).collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct PdfDocument {
    pub title: String,
    pub author: String,
    pub pages: Vec<PdfPage>,
}

impl PdfDocument {
    pub fn new(title: impl Into<String>, author: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            author: author.into(),
            pages: Vec::new(),
        }
    }

    pub fn page(&mut self, width_mm: f64, height_mm: f64) -> &mut PdfPage {
        self.pages.push(PdfPage {
            width_mm,
            height_mm,
            ops: Vec::new(),
        });
        self.pages.last_mut().unwrap()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut objs: Vec<Vec<u8>> = Vec::new();
        let mut add = |body: Vec<u8>| -> usize {
            objs.push(body);
            objs.len()
        };

        let catalog = add(Vec::new());
        let pages_id = add(Vec::new());
        let f1 = add(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        );
        let f2 = add(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        );

        let fallback = [PdfPage {
            width_mm: 210.0,
            height_mm: 297.0,
            ops: Vec::new(),
        }];
        let pages: &[PdfPage] = if self.pages.is_empty() {
            &fallback
        } else {
            &self.pages
        };

        let mut kids = Vec::with_capacity(pages.len());
        for pg in pages {
            let data = pg.content_bytes();
            let mut stream = format!("<< /Length {} >>\nstream\n", data.len()).into_bytes();
            stream.extend_from_slice(&data);
            stream.extend_from_slice(b"endstream");
            let cid = add(stream);
            let media = format!(
                "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 {f1} 0 R /F2 {f2} 0 R >> >> /Contents {cid} 0 R >>",
                fmt_num(pg.width_mm * MM),
                fmt_num(pg.height_mm * MM)
            );
            kids.push(add(media.into_bytes()));
        }

        let mut info = b"<< /Producer (rslaser) /Title (".to_vec();
        info.extend_from_slice(&pdf_escape(&winansi(&self.title)));
        info.extend_from_slice(b") /Author (");
        info.extend_from_slice(&pdf_escape(&winansi(&self.author)));
        info.extend_from_slice(b") >>");
        let info_id = add(info);

        objs[catalog - 1] = format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes();
        let kids_str = kids
            .iter()
            .map(|k| format!("{k} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        objs[pages_id - 1] = format!(
            "<< /Type /Pages /Kids [{kids_str}] /Count {} >>",
            kids.len()
        )
        .into_bytes();

        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");
        let mut offsets = Vec::with_capacity(objs.len());
        for (i, body) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {catalog} 0 R /Info {info_id} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}
