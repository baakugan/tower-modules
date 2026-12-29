//! Phase and error codes of the lab engine. A code plus its JSON args is the whole message: the frontend
//! renders it through the i18n keys `lab.phase.<code>` / `lab.err.<code>` (English in one app, German in
//! the other), so no human text crosses the wire.
//!
//! Args (numbers in MiB / seconds unless named): `queued {pos}`, `waiting_gpu {device, holder}`,
//! `waiting_ram {need_mib, free_mib, top:[{unit, mib, swap_mib}]}`, `settling {need_mib, free_mib}`,
//! `rendering {step?, steps?}`, `released_for {holder}`, `cooldown {s_left}`,
//! `wait_timeout {minutes, last_blocker}`, `guard_abort {free_mib, floor_mib, psi}`,
//! `engine_oom_capped {cap_mib}`, `engine_crashed {tail}`, `engine_start_timeout {s}`, `cuda_oom {device}`,
//! `recipe_missing_model {file}`, `engine_failed {message}`, `tool_unknown {tool}`,
//! `engine_unknown {engine}`, `engine_disabled {engine}`, `text_too_long {field, max}`,
//! `run_not_done {run}`, `run_other_subject {run}`, `run_missing {run}`, `hex_invalid {hex}`, `directions_invalid {value}`,
//! `target_px_invalid {value}`, `post_invalid {value}`, `op_invalid {op}`, `file_missing {sha}`.
//! Every other code carries `{}`.

pub const PHASES: &[&str] = &[
    "queued",
    "waiting_gpu",
    "waiting_ram",
    "settling",
    "starting",
    "uploading",
    "rendering",
    "saving",
    "released_for",
    "cooldown",
];

pub const ERRORS: &[&str] = &[
    // safety / engine
    "queue_unreachable",
    "wait_timeout",
    "guard_abort",
    "engine_oom_capped",
    "engine_crashed",
    "engine_start_timeout",
    "cuda_oom",
    "recipe_missing_model",
    "engine_failed",
    "engine_unreachable",
    "cooldown",
    "cancelled",
    // subject / apply (raised by the app frontend)
    "subject_gone",
    "source_changed",
    "apply_not_done",
    "apply_no_target",
    // request validation
    "tool_unknown",
    "engine_unknown",
    "engine_disabled",
    "tool_input_mismatch",
    "images_empty",
    "image_duplicate",
    "multi_not_allowed",
    "run_not_done",
    "run_other_subject",
    "run_missing",
    "prompt_missing",
    "target_missing",
    "color_missing",
    "hex_invalid",
    "bbox_invalid",
    "text_too_long",
    "upload_required",
    "directions_invalid",
    "target_px_invalid",
    "post_invalid",
    "op_invalid",
    "file_missing",
];

pub fn is_phase(c: &str) -> bool {
    PHASES.contains(&c)
}

pub fn is_error(c: &str) -> bool {
    ERRORS.contains(&c)
}

/// The args each error code must carry (the contract list above); used by the daemon's `error_args` test
/// and by anyone building a [`crate::wire::Coded`] by hand.
pub fn error_arg_keys(code: &str) -> &'static [&'static str] {
    match code {
        "wait_timeout" => &["minutes", "last_blocker"],
        "guard_abort" => &["free_mib", "floor_mib", "psi"],
        "engine_oom_capped" => &["cap_mib"],
        "engine_crashed" => &["tail"],
        "engine_start_timeout" => &["s"],
        "cuda_oom" => &["device"],
        "recipe_missing_model" => &["file"],
        "engine_failed" => &["message"],
        "cooldown" => &["s_left"],
        "tool_unknown" => &["tool"],
        "engine_unknown" | "engine_disabled" => &["engine"],
        "text_too_long" => &["field", "max"],
        "run_not_done" | "run_other_subject" | "run_missing" => &["run"],
        "hex_invalid" => &["hex"],
        "directions_invalid" | "target_px_invalid" | "post_invalid" => &["value"],
        "op_invalid" => &["op"],
        "file_missing" => &["sha"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unique_and_disjoint() {
        let mut all: Vec<&str> = PHASES.iter().chain(ERRORS).copied().collect();
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        // `cooldown` is both a phase (waiting it out) and an error (a run refused during it)
        assert_eq!(all.len(), n - 1);
        assert!(is_phase("waiting_ram") && is_error("guard_abort") && !is_error("nope"));
        assert!(ERRORS.iter().all(|c| error_arg_keys(c).iter().all(|k| !k.is_empty())));
    }
}
