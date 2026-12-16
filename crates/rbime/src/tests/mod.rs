//! Scenario tests. `harness` has the recording fake environment and the helpers; every other module
//! is a group of scenarios mirroring behaviour read in the Android 16 QPR2 sources (the function
//! each scenario mirrors is named in its comment).

#[macro_use]
mod harness;

mod clients;
mod focus;
mod ime_calls;
mod lifecycle;
mod matrix;
mod methods;
mod props;
mod visibility;
