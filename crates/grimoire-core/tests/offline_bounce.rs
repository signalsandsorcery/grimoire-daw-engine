//! Deterministic offline bounce integration test across `GrimoireCore`, `Procession`, and `Leyline`.

use std::sync::Arc;

use grimoire_core::{CoreCommand, GrimoireCore, NullPluginHost, ProjectId, WorkBudget};
use leyline::{Config, ConnectOptions, Description, Env, Io, Node, NodeId, Ports, Process, When};
use procession::{
    AudioId, AudioSource, Body, Caps, Config as ProcConfig, Lane, LaneId, LaneKind, PPQ, Plan,
    Player as ProcPlayer, PlayerCaps, Region, RegionId, Sequencer, Source, TestMap, Timeline,
    Window,
};

#[derive(Clone, PartialEq)]
enum BounceNodeKind {
    GrimoireTimelineSource { stop_frame: u64 },
    Gain { gain: f32 },
}

#[derive(Clone)]
struct BounceNode(BounceNodeKind);

enum BounceState {
    GrimoireTimelineSource {
        core: Box<GrimoireCore<NullPluginHost>>,
        player: Box<ProcPlayer>,
        region_active: bool,
        scratch: Vec<f32>,
        events: Vec<(u32, Body)>,
    },
    Gain {
        gain: f32,
    },
}

impl Node for BounceNode {
    type State = BounceState;
    type Event = ();

    fn ports(&self) -> Ports<'_> {
        match self.0 {
            BounceNodeKind::GrimoireTimelineSource { .. } => Ports::new(&[], &[1]),
            BounceNodeKind::Gain { .. } => Ports::new(&[1], &[1]),
        }
    }

    fn compatible_with(&self, older: &Self) -> bool {
        self.0 == older.0
    }

    fn make_state(&self, env: &Env) -> BounceState {
        match self.0 {
            BounceNodeKind::GrimoireTimelineSource { stop_frame } => {
                let rate = env.sample_rate;
                let mut core = GrimoireCore::new(NullPluginHost, rate);
                let budget = WorkBudget {
                    max_units: 8,
                    has_background_executor: false,
                };
                core.submit(
                    CoreCommand::OpenProject {
                        project: ProjectId(1),
                        initial_revision: 1,
                    },
                    budget,
                )
                .unwrap();
                core.submit(
                    CoreCommand::Play {
                        activation_frame: 0,
                        tone_hz: 220.0,
                    },
                    budget,
                )
                .unwrap();
                core.submit(
                    CoreCommand::Stop {
                        activation_frame: stop_frame,
                    },
                    budget,
                )
                .unwrap();

                let timeline = Timeline {
                    lanes: vec![
                        Lane::new(LaneId(1), LaneKind::Audio).with_region(Region::new(
                            RegionId(1),
                            0,
                            2 * PPQ,
                            Source::Audio {
                                id: AudioId(1),
                                window: Window::at(0),
                            },
                        )),
                    ],
                    sources: vec![AudioSource {
                        id: AudioId(1),
                        frames: stop_frame,
                        sample_rate: rate,
                    }],
                    ..Timeline::default()
                };
                let proc_cfg = ProcConfig::defaults(rate, 256, Caps::fitting(&timeline));
                let map = Arc::new(TestMap::new(rate, 120_000));
                let mut seq = Sequencer::new(proc_cfg, map).unwrap();
                seq.set_timeline(&timeline, 0).unwrap();
                seq.play(0).unwrap();

                let mut player = ProcPlayer::new(PlayerCaps {
                    queued_events: 64,
                    held_notes: 8,
                    lanes: 2,
                });
                let mut plan = Plan::with_capacity(64);
                loop {
                    plan.clear();
                    let compiled = seq.compile(stop_frame + 1024, &mut plan).unwrap();
                    for &ev in plan.events() {
                        player.push(ev).unwrap();
                    }
                    if compiled.complete {
                        break;
                    }
                }

                BounceState::GrimoireTimelineSource {
                    core: Box::new(core),
                    player: Box::new(player),
                    region_active: false,
                    scratch: vec![0.0; env.max_block as usize],
                    events: Vec::with_capacity(16),
                }
            }
            BounceNodeKind::Gain { gain } => BounceState::Gain { gain },
        }
    }

    fn process(&self, state: &mut BounceState, cx: &mut Process<'_, ()>) {
        let base = cx.frame();
        let frames = cx.frames();
        match state {
            BounceState::GrimoireTimelineSource {
                core,
                player,
                region_active,
                scratch,
                events,
            } => {
                core.render_block(&mut scratch[..frames]);
                events.clear();
                player.render(base, frames as u32, &mut |off, ev| {
                    events.push((off, ev.body));
                });

                let mut outputs = cx.outputs();
                let mut port = outputs.port(0);
                let out_ch = port.channel(0);
                let mut ev_idx = 0usize;
                for i in 0..frames {
                    while ev_idx < events.len() && events[ev_idx].0 <= i as u32 {
                        match events[ev_idx].1 {
                            Body::RegionStart { .. } => *region_active = true,
                            Body::RegionStop { .. } => *region_active = false,
                            _ => {}
                        }
                        ev_idx += 1;
                    }
                    out_ch[i] = if *region_active { scratch[i] } else { 0.0 };
                }
            }
            BounceState::Gain { gain } => {
                let (inputs, mut outputs) = cx.split();
                let in_ch = inputs.port(0).channel(0);
                let mut out_port = outputs.port(0);
                let out_ch = out_port.channel(0);
                for i in 0..frames {
                    out_ch[i] = in_ch[i] * *gain;
                }
            }
        }
    }
}

fn render_bounce(block_size: usize, total_frames: usize) -> Vec<f32> {
    let mut cfg = Config::new(48_000, block_size as u32);
    cfg.max_nodes = 16;
    cfg.max_connections = 16;
    cfg.max_fading_nodes = 16;
    cfg.max_fading_connections = 16;
    let (mut control, mut audio) = leyline::new::<BounceNode>(cfg).expect("valid leyline config");

    let quiet = ConnectOptions::new().with_fade(false);
    let src = NodeId(1);
    let gain = NodeId(2);
    let mut d = Description::new();
    d.add(
        src,
        BounceNode(BounceNodeKind::GrimoireTimelineSource { stop_frame: 48_000 }),
    )
    .add(gain, BounceNode(BounceNodeKind::Gain { gain: 0.5 }))
    .connect_with(src.port(0), gain.port(0), quiet)
    .connect_output_with(gain.port(0), 0, quiet);

    control.publish(d, When::Asap).expect("graph compiles");

    let mut out_l = vec![0.0f32; block_size];
    let mut out_r = vec![0.0f32; block_size];
    let mut bounced = Vec::with_capacity(total_frames);
    for _ in 0..(total_frames / block_size) {
        let mut outs = [out_l.as_mut_slice(), out_r.as_mut_slice()];
        audio.process(Io::new(block_size, &[], &mut outs));
        bounced.extend_from_slice(&out_l);
    }
    bounced
}

#[test]
fn deterministic_offline_bounce_across_grimoire_procession_and_leyline() {
    let total_frames = 59_904; // divisible by both 64 and 256, > 48_000 stop frame
    let bounce_64 = render_bounce(64, total_frames);
    let bounce_256 = render_bounce(256, total_frames);

    assert_eq!(
        bounce_64, bounce_256,
        "offline bounce must be bit-identical across 64-frame and 256-frame blocks"
    );
    assert!(
        bounce_64[..48_000].iter().any(|&s| s.abs() > 0.05),
        "active Grimoire + Procession region [0, 48_000) must produce audio"
    );
    assert!(
        bounce_64[48_000..].iter().all(|&s| s == 0.0),
        "post-Stop / post-RegionStop tail [48_000, 59_904) must be exact silence"
    );
}
