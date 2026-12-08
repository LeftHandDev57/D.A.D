use egui::{Context, ViewportId};

pub(crate) fn now(ctx: &Context) -> u64 {
    ctx.cumulative_pass_nr_for(ViewportId::ROOT)
}

/// Whether the widget was shown in the pass D.A.D. is finishing.
pub(crate) fn is_latest(ctx: &Context, pass: u64) -> bool {
    pass == now(ctx)
}
