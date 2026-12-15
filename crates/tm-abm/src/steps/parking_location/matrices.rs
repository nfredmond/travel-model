//! Parking vehicle endpoints in ActivitySim 1.6.0 trip_matrices.py:163-193,
//! restored at :239-243. ActivitySim, Copyright (c) Zephyr Foundation,
//! BSD-3-Clause. See licenses/ and THIRD-PARTY-NOTICES.md.

use crate::error::{Error, Result};
use crate::pipeline::Pipeline;
use crate::steps::expressions::assign_in_place;
use tm_core::table::{Column, Table};
use tm_expr::{Frame, value::Index};

pub(crate) struct Endpoints {
    origin: Column,
    destination: Column,
}

pub(crate) fn adjust(p: &Pipeline, trips: &mut Table) -> Result<Endpoints> {
    let settings = super::read_settings(p, "parking_location_choice.yaml")?;
    let parking_name = super::name(&settings, "ALT_DEST_COL_NAME", "parking_zone")?;
    let parking_col = trips.column(&parking_name)?.clone();
    let parking = parking_col
        .to_f64()
        .ok_or_else(|| Error::new("parking matrix destinations must be numeric"))?;
    let modes = settings.str_list("AUTO_MODES")?;
    let trip_modes = trips.column("trip_mode")?;
    // Pydantic AUTO_MODES are strings. Numeric trip modes do not match those
    // strings in pandas.isin, even when their printed codes are identical.
    let labels = match trip_modes {
        Column::Str(_) | Column::Cat { .. } => {
            crate::tours::table::labels(trip_modes, "trip_mode")?
        }
        _ => vec![None; trips.len()],
    };
    let tours = trips
        .column("tour_id")?
        .to_i64()
        .ok_or_else(|| Error::new("parking matrix tour_id must be integer"))?;
    let original = Endpoints {
        origin: trips.column("origin")?.clone(),
        destination: trips.column("destination")?.clone(),
    };
    trips.set("true_origin", original.origin.clone())?;
    trips.set("true_destination", original.destination.clone())?;
    let origin_parking: Vec<_> = (0..trips.len())
        .map(|i| {
            if i > 0
                && tours[i] == tours[i - 1]
                && labels[i].as_ref().is_some_and(|m| modes.contains(m))
            {
                parking[i - 1]
            } else {
                -1.
            }
        })
        .collect();
    trips.set("origin_parking_zone", Column::F64(origin_parking.clone()))?;
    // Destination replacement applies to every positive parking choice, even
    // non-auto rows. AUTO_MODES filters the shifted origin replacement only.
    for (target, source, values) in [
        ("destination", parking_col, &parking),
        (
            "origin",
            Column::F64(origin_parking.clone()),
            &origin_parking,
        ),
    ] {
        let rows: Vec<_> = values
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| (v > 0.).then_some(i))
            .collect();
        if !rows.is_empty() {
            let mut frame = Frame::new(Index::new(
                Some(trips.index_name()),
                rows.iter().map(|&i| trips.index()[i]).collect(),
            ));
            frame.set(target, source.take(&rows));
            assign_in_place(trips, &frame)?;
        }
    }
    Ok(original)
}

pub(crate) fn restore(trips: &mut Table, original: Endpoints) -> Result<()> {
    trips.set("origin", original.origin)?;
    trips.set("destination", original.destination)?;
    trips.drop("true_origin")?;
    trips.drop("true_destination")?;
    Ok(())
}
