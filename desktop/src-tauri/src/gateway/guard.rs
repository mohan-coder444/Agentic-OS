// Which upstreams keyed traffic may go to. The standalone gateway reports
// nothing here and forwards freely. The desktop reports which listeners it
// owns; a request to one of them is accepted against that claim and sent only
// if the same claim still holds on the connection that will carry it.

use std::sync::Arc;

/// Says whether the desktop's own agent is the one behind the agent upstream.
pub type AgentGate = Arc<dyn Fn() -> bool + Send + Sync>;
/// Changes when that agent does.
pub type AgentIdentity = Arc<dyn Fn() -> u64 + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Service {
    Auth,
    Chat,
    Agent,
    Cookbook,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Claim {
    service: Service,
    // Times a core listener had been lost, or the agent's identity.
    seen: u64,
}

#[derive(Clone, Copy, Default)]
struct Port {
    owned: bool,
    lost: u64,
}

#[derive(Default)]
pub(super) struct Guards {
    // Auth, chat and Cookbook. None until the desktop first reports ownership.
    core: Option<[Port; 3]>,
    pub(super) agent: Option<AgentGate>,
    pub(super) identity: Option<AgentIdentity>,
    pub(super) before_send: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Guards {
    pub(super) fn set_core(&mut self, owned: [bool; 3]) {
        let ports = self.core.get_or_insert_with(Default::default);
        for (port, owned) in ports.iter_mut().zip(owned) {
            if port.owned && !owned {
                port.lost += 1;
            }
            port.owned = owned;
        }
    }

    fn port(&self, service: Service) -> Option<Port> {
        let index = match service {
            Service::Auth => 0,
            Service::Chat => 1,
            Service::Cookbook => 2,
            Service::Agent => return None,
        };
        self.core.map(|ports| ports[index])
    }
}

/// `Ok(None)` when nothing guards `service`, `Err` when it is refused. The
/// agent closures run without the lock: they take the app's own locks.
pub(super) fn claim(
    guards: &std::sync::RwLock<Guards>,
    service: Service,
) -> Result<Option<Claim>, ()> {
    let (port, agent, identity) = {
        let guards = guards.read().expect("gateway lock poisoned");
        (
            guards.port(service),
            guards.agent.clone(),
            guards.identity.clone(),
        )
    };
    if service != Service::Agent {
        return match port {
            None => Ok(None),
            Some(port) if port.owned => Ok(Some(Claim {
                service,
                seen: port.lost,
            })),
            Some(_) => Err(()),
        };
    }
    let Some(agent) = agent else {
        return Ok(None);
    };
    // Read before the gate is asked, so an agent replaced after it shows.
    let seen = identity.map_or(0, |identity| identity());
    if agent() {
        Ok(Some(Claim { service, seen }))
    } else {
        Err(())
    }
}

pub(super) fn still_holds(guards: &std::sync::RwLock<Guards>, held: Claim) -> bool {
    matches!(
        claim(guards, held.service),
        Ok(Some(now)) if now.seen == held.seen
    )
}
