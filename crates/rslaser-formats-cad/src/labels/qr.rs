//! QR label construction re-using `cad::qr::qr_matrix`.

pub use crate::cad::qr::qr_matrix;
use crate::labels::pdf::PdfDocument;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelSpec {
    pub title: String,
    pub part_id: String,
    pub quantity: usize,
    pub qr_payload: String,
    pub width_mm: f64,
    pub height_mm: f64,
}

pub fn build_qr_label_pdf(spec: &LabelSpec) -> Result<Vec<u8>, String> {
    let matrix = qr_matrix(&spec.qr_payload)?;
    let mut doc = PdfDocument::new(&spec.title, "rslaser");
    let w = spec.width_mm.max(20.0);
    let h = spec.height_mm.max(15.0);
    let pg = doc.page(w, h);
    let pad = (w.min(h) * 0.06).max(1.5);
    pg.rect(0.3, 0.3, w - 0.6, h - 0.6, 0.1);
    let qr_sz = (h - 2.0 * pad).min(w * 0.36);
    pg.qr(w - pad - qr_sz, (h - qr_sz) * 0.5, qr_sz, &matrix);
    pg.text(pad, pad + 5.0, &spec.part_id, 10.0, true);
    pg.text(pad, pad + 10.0, &spec.title, 8.0, false);
    pg.text(
        pad,
        pad + 15.0,
        &format!("Qty: {}", spec.quantity),
        8.0,
        false,
    );
    Ok(doc.to_bytes())
}
