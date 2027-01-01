use crate::common::{
    bus::{self, PluginParameters},
    clap_harness::{ParamSharedState, ParamSpec},
};

pub fn parameter_snapshot<P: ParamSpec>(shared: &ParamSharedState<P>) -> PluginParameters {
    let mut parameters = PluginParameters::default();
    for (index, value) in parameters.values.iter_mut().enumerate() {
        if let Some(id) = P::from_raw(index as u32) {
            *value = shared.params.get(id);
        }
    }
    parameters
}

pub fn publish_parameters<P: ParamSpec>(
    shared: &ParamSharedState<P>,
    slot: u32,
    published: &mut PluginParameters,
) {
    let mut next = parameter_snapshot(shared);
    if next.values == published.values {
        return;
    }
    next.revision = published.revision.wrapping_add(1).max(1);
    bus::write_plugin_parameters(slot, &next);
    *published = next;
}

pub fn apply_command_values<P: ParamSpec>(
    commands: PluginParameters,
    mut set_param: impl FnMut(P, f64),
) {
    for (index, value) in commands.values.into_iter().enumerate() {
        if let Some(id) = P::from_raw(index as u32) {
            set_param(id, value);
        }
    }
}

pub fn take_remote_commands(slot: u32, last_revision: &mut u64) -> Option<PluginParameters> {
    let mut commands = PluginParameters::default();
    if !bus::read_plugin_commands(slot, &mut commands) || commands.revision == *last_revision {
        return None;
    }
    *last_revision = commands.revision;
    Some(commands)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::params::{PARAMS, ParamId};

    #[test]
    fn snapshots_use_the_plugins_current_values() {
        let shared = ParamSharedState::<ParamId>::default();
        let snapshot = parameter_snapshot(&shared);
        for (index, definition) in PARAMS.iter().enumerate() {
            assert_eq!(snapshot.values[index], definition.default);
        }
    }

    #[test]
    fn command_values_reach_their_parameter_ids() {
        let mut commands = PluginParameters::default();
        commands.values[ParamId::Threshold.as_index()] = -12.5;
        commands.values[ParamId::Channels.as_index()] = 1.0;
        let mut applied = Vec::new();
        apply_command_values(commands, |id, value| applied.push((id, value)));

        assert_eq!(applied.len(), PARAMS.len());
        assert_eq!(
            applied[ParamId::Threshold.as_index()],
            (ParamId::Threshold, -12.5)
        );
        assert_eq!(
            applied[ParamId::Channels.as_index()],
            (ParamId::Channels, 1.0)
        );
    }
}
