//! ActivitySim 1.6.0 `abm/models/transit_pass_ownership.py:34-120`.
//! All persons choose; output values are integer alternative positions.

use super::telecommute_status::{WorkerModel, run_worker_model};
use crate::error::Result;
use crate::pipeline::Pipeline;

pub fn transit_pass_ownership(p: &mut Pipeline) -> Result<()> {
    run_worker_model(p, WorkerModel::Ownership)
}
