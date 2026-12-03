//! The group contract: one instance per group. All logic lives in `ld-common`
//! (`state.rs`) so it is tested natively; this is the FFI wrapper.
#![allow(unexpected_cfgs)]

use freenet_stdlib::prelude::*;
use ld_common::state::{update, GroupState};
use ld_common::GroupParams;

#[allow(dead_code)]
struct Contract;

fn params_of(p: &Parameters<'static>) -> Result<GroupParams, ContractError> {
    GroupParams::from_bytes(p.as_ref()).map_err(ContractError::Deser)
}

fn invalid(reason: String) -> ContractError {
    ContractError::InvalidUpdateWithInfo { reason }
}

#[contract]
impl ContractInterface for Contract {
    fn validate_state(
        parameters: Parameters<'static>,
        state: State<'static>,
        _related: RelatedContracts<'static>,
    ) -> Result<ValidateResult, ContractError> {
        let params = params_of(&parameters)?;
        Ok(match GroupState::validate(&params, state.as_ref()) {
            Ok(_) => ValidateResult::Valid,
            Err(_) => ValidateResult::Invalid,
        })
    }

    fn update_state(
        parameters: Parameters<'static>,
        state: State<'static>,
        data: Vec<UpdateData<'static>>,
    ) -> Result<UpdateModification<'static>, ContractError> {
        let params = params_of(&parameters)?;
        let mut states: Vec<Vec<u8>> = Vec::new();
        let mut deltas: Vec<Vec<u8>> = Vec::new();
        for d in data {
            match d {
                UpdateData::State(s) => states.push(s.as_ref().to_vec()),
                UpdateData::Delta(d) => deltas.push(d.as_ref().to_vec()),
                UpdateData::StateAndDelta { state, delta } => {
                    states.push(state.as_ref().to_vec());
                    deltas.push(delta.as_ref().to_vec());
                }
                // This contract reads no related contracts.
                _ => return Err(invalid("unsupported update data".into())),
            }
        }
        let s: Vec<&[u8]> = states.iter().map(|v| v.as_slice()).collect();
        let d: Vec<&[u8]> = deltas.iter().map(|v| v.as_slice()).collect();
        let next = update(&params, state.as_ref(), &s, &d).map_err(invalid)?;
        Ok(UpdateModification::valid(State::from(next)))
    }

    fn summarize_state(
        _parameters: Parameters<'static>,
        state: State<'static>,
    ) -> Result<StateSummary<'static>, ContractError> {
        let s = GroupState::decode(state.as_ref()).map_err(ContractError::Deser)?;
        Ok(StateSummary::from(s.summary()))
    }

    fn get_state_delta(
        _parameters: Parameters<'static>,
        state: State<'static>,
        summary: StateSummary<'static>,
    ) -> Result<StateDelta<'static>, ContractError> {
        let s = GroupState::decode(state.as_ref()).map_err(ContractError::Deser)?;
        let d = s
            .delta_for(summary.as_ref())
            .map_err(ContractError::Deser)?;
        Ok(StateDelta::from(d.to_bytes()))
    }
}
