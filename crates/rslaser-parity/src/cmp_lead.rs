//! App-level lead parity (`引线`): `out/app_files/basic_r2000.chf` vs
//! `out/app_files_lead/basic_r2000.chf`, checking `rslaser_formats_cad::chf`,
//! `rslaser_cam_nc::cam::leads`, and `rslaser_parity_ports::ordering::choose_start_with_lead`.

use crate::{ParityContext, ParityResult, Status};
use rslaser_cam_nc::cam::leads::{lead_in, lead_out};
use rslaser_formats_cad::chf::{dumps_chf, loads_chf};
use rslaser_model::{LeadParams, Point};
use rslaser_parity_ports::ordering::choose_start_with_lead;
use serde_json::json;

pub fn run(ctx: &ParityContext) -> Vec<ParityResult> {
    let base_path = ctx.out_dir.join("app_files").join("basic_r2000.chf");
    let lead_path = ctx.out_dir.join("app_files_lead").join("basic_r2000.chf");
    if !base_path.exists() || !lead_path.exists() {
        return vec![ParityResult::skip(
            "MainApp lead (引线)",
            "basic_r2000",
            format!("missing {} or {}", base_path.display(), lead_path.display()),
        )];
    }

    let (Ok(base_raw), Ok(lead_raw)) = (std::fs::read(&base_path), std::fs::read(&lead_path))
    else {
        return vec![ParityResult::error(
            "MainApp lead (引线)",
            "basic_r2000",
            "failed to read .chf",
        )];
    };
    let (Ok(base), Ok(lead)) = (loads_chf(&base_raw), loads_chf(&lead_raw)) else {
        return vec![ParityResult::error(
            "MainApp lead (引线)",
            "basic_r2000",
            "loads_chf failed",
        )];
    };

    // Byte-exact round-trip of `basic_r2000.chf` exported with leads.
    let rt_ok = dumps_chf(&lead, lead.version).is_ok_and(|b| b == lead_raw);
    let mut out = vec![ParityResult::new(
        "formats.chf round trip (lead file)",
        "app_files_lead/basic_r2000.chf",
        if rt_ok { Status::Match } else { Status::Differ },
        "byte-identical",
        json!({ "bytes": lead_raw.len() }),
    )];

    let mut orig_rows = Vec::new();
    let mut first_with_lead: Option<LeadParams> = None;
    let mut first_with_lead_out: Option<LeadParams> = None;
    let mut closed_only = true;

    for p in &lead.parts {
        for c in &p.contours {
            let cr = c.craft.as_ref().unwrap_or(&p.craft);
            let has_in = cr.lead_in.kind != 0;
            if has_in && !c.closed {
                closed_only = false;
            }
            if has_in && first_with_lead.is_none() {
                first_with_lead = Some(cr.lead_in);
                first_with_lead_out = Some(cr.lead_out);
            }
            orig_rows.push((
                c.closed,
                cr.lead_in,
                cr.lead_out,
                cr.start_param.unwrap_or(0.0),
            ));
        }
    }

    // Verify extracted lead defaults produce valid geometry via `rslaser_cam_nc::cam::leads`.
    let default_in = first_with_lead.unwrap_or_default();
    let default_out = first_with_lead_out.unwrap_or_default();
    let li_segs = lead_in(
        Point::new(0.0, 0.0),
        Point::new(1.0, 0.0),
        &default_in,
        false,
    );
    let lo_segs = lead_out(
        Point::new(0.0, 0.0),
        Point::new(1.0, 0.0),
        &default_out,
        false,
    );
    let leads_ok = !li_segs.is_empty()
        && (li_segs[0].length() - default_in.length).abs() < 1e-9
        && (default_out.kind == 0 || !lo_segs.is_empty());

    out.push(ParityResult::new(
        "MainApp lead (引线) defaults & geometry",
        "basic_r2000.chf lead_in/lead_out",
        if leads_ok && closed_only { Status::Match } else { Status::Differ },
        "closed-only targets; rslaser_cam_nc::cam::leads matches length",
        json!({
            "orig_lead_in": [default_in.kind, default_in.length, default_in.angle_deg, default_in.radius],
            "orig_lead_out": [default_out.kind, default_out.length, default_out.angle_deg, default_out.radius],
            "closed_only": closed_only,
            "lead_in_seg_count": li_segs.len(),
            "lead_in_len": li_segs.first().map(|s| s.length()).unwrap_or(0.0),
        }),
    ));

    // Verify `choose_start_with_lead` reproduces MainApp's stored `start_param` on closed contours.
    let mut start_rows = Vec::new();
    let mut start_diffs = 0usize;
    let base_contours: Vec<_> = base.parts.iter().flat_map(|p| &p.contours).collect();
    for ((closed, li, _, orig_sp), bc) in orig_rows.iter().zip(base_contours.iter()) {
        if li.kind == 0 || !closed {
            continue;
        }
        let len = bc.length();
        let rust_sp = if len > 0.0 {
            choose_start_with_lead(bc, 0, li.length, 0.0) / len
        } else {
            0.0
        };
        let err = (orig_sp - rust_sp).abs();
        if err > 1e-5 {
            start_diffs += 1;
        }
        start_rows.push(json!({
            "orig_start_param": orig_sp,
            "rust_start_param": rust_sp,
            "err": err,
        }));
    }

    out.push(
        ParityResult::new(
            "MainApp lead (引线) start position",
            "choose_start_with_lead(mode 0) vs basic_r2000_lead.chf",
            if !start_rows.is_empty() && start_diffs == 0 {
                Status::Match
            } else {
                Status::Differ
            },
            "|d(start_param)| <= 1e-5",
            json!({ "contours_checked": start_rows.len(), "diffs": start_diffs, "rows": start_rows }),
        )
        .with_responsible(if start_diffs == 0 { "" } else { "rslaser-parity-ports::ordering::choose_start_with_lead" }),
    );

    out
}
