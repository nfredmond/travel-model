//! ActivitySim 1.6.0 `abm/models/transit_pass_subsidy.py:34-125`.
//! Preprocessing precedes the optional chooser filter; excluded persons get zero.

use super::telecommute_status::{WorkerModel, run_worker_model};
use crate::error::Result;
use crate::pipeline::Pipeline;

pub fn transit_pass_subsidy(p: &mut Pipeline) -> Result<()> {
    run_worker_model(p, WorkerModel::Subsidy)
}
