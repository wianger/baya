//! Round J #2. A resume snapshot can start a turn before Ready drains the queue.

use std::sync::Arc;
use std::time::Duration;

use acp_worker::core::{AgentCommand, Core, Now, Steering};
use acp_worker::patch::Canonical;
use core_schema::event::{Activity, AgentInfo, Block, BlockContent, PromptSupport};
use core_schema::ids::{BlockId, PromptId, Seq, TurnId, UnixMillis};
use core_schema::worker::WorkerReply;
use testkit::SeqRng;

const NOW: Now = Now {
    wall: UnixMillis(1_000),
    mono: Duration::ZERO,
};

fn ready(core: &mut Core) {
    let info = AgentInfo {
        name: "fake".into(),
        title: None,
        version: "1".into(),
        protocol: 2,
        prompt: PromptSupport::default(),
    };
    core.agent_ready(info, "bound".into(), Steering::Native, NOW);
}

#[test]
fn autonomous_turn_leaves_unsent_prompts_queued_across_restart() {
    let rng = Arc::new(SeqRng::new(7));
    let mut core = Core::start(vec![], None, Steering::Native, rng.clone(), NOW);
    ready(&mut core);
    core.agent_lost("connection lost", NOW);

    // Deliberately enqueue in reverse ID order. Both are promised the next turn.
    let queued = [(9, "first"), (2, "second")].map(|(n, text)| {
        (
            PromptId([n; 16]),
            vec![Block {
                id: BlockId(0),
                content: BlockContent::Text(text.into()),
            }],
        )
    });
    for (id, content) in &queued {
        assert_eq!(
            core.prompt(*id, content.clone(), NOW),
            Ok(WorkerReply::PromptQueued {
                turn_target: TurnId(1)
            })
        );
    }

    // ACP v2 reports current work before resume returns. That work started
    // independently and neither of our prompts has gone to the agent.
    core.apply(Canonical::Activity(Activity::Running), NOW);
    ready(&mut core);
    assert_eq!(core.running_turn(), Some(TurnId(1)));
    assert_eq!(core.status().queued, 2);
    assert_eq!(core.take_effects().agent, Vec::<AgentCommand>::new());

    // Crash before idle. Capture the log before probing deduplication so
    // retrying cannot accidentally repair the persisted queue.
    let log = core.entities().since(Seq(0));
    let meta = core.meta(NOW.wall);
    let retry = core.prompt(queued[0].0, queued[0].1.clone(), NOW);
    let mut recovered = Core::start(log, Some(meta), Steering::Native, rng, NOW);
    let restored = recovered.status().queued;
    ready(&mut recovered);
    let sent = recovered.take_effects().agent;

    assert_eq!(
        (restored, retry),
        (
            2,
            Ok(WorkerReply::PromptQueued {
                turn_target: TurnId(2)
            })
        ),
        "the autonomous turn must not consume either prompt"
    );
    assert_eq!(
        sent,
        [AgentCommand::Prompt {
            turn: TurnId(2),
            prompts: queued.to_vec()
        }]
    );
    assert_eq!(recovered.status().queued, 0);
}
