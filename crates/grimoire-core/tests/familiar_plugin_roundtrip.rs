//! Integration test wiring `GrimoireCore` -> `summoner_web::WebPluginHost` -> `familiar_wasm_abi::GainProcessor`.

use familiar_wasm_abi::{
    FAMILIAR_ABI_V1, FamiliarProcessor, GainProcessor, validate_and_process,
};
use grimoire_core::{
    CoreCommand, CoreError, GrimoireCore, PluginFormat, PluginHost, PluginSpec, ProjectId,
    WorkBudget,
};
use summoner_web::{LoadResolution, WebPluginHost, WebPluginSource};

struct SummonerWebBridge {
    host: WebPluginHost,
    loaded: Vec<String>,
}

impl SummonerWebBridge {
    fn new(host: WebPluginHost) -> Self {
        Self {
            host,
            loaded: Vec::new(),
        }
    }
}

impl PluginHost for SummonerWebBridge {
    fn backend_name(&self) -> &str {
        "summoner-web"
    }

    fn load_plugin(&mut self, spec: &PluginSpec) -> Result<(), CoreError> {
        let resolution = self
            .host
            .resolve_load(&spec.id)
            .map_err(|e| CoreError::Unsupported {
                reason: e.to_string(),
            })?;
        match (spec.format, resolution) {
            (PluginFormat::FamiliarWasm, LoadResolution::InWorkletWasm { .. }) => {
                self.loaded.push(spec.id.clone());
                Ok(())
            }
            (_, LoadResolution::Unavailable { reason, .. }) => {
                Err(CoreError::Unsupported { reason })
            }
            (fmt, other) => Err(CoreError::Unsupported {
                reason: format!("format {fmt:?} incompatible with resolution {other:?}"),
            }),
        }
    }
}

#[test]
fn grimoire_summoner_familiar_abi_v1_dsp_and_param_roundtrip() {
    let mut web_host = WebPluginHost::default();
    web_host.register(
        "familiar:gain",
        WebPluginSource::FamiliarWasm {
            module_uri: "/wasm/gain.wasm".into(),
        },
    );
    web_host.register(
        "vst3:native-only",
        WebPluginSource::CompanionNative {
            native_id: "vst3:native-only".into(),
            fallback_id: None,
        },
    );

    let mut core = GrimoireCore::new(SummonerWebBridge::new(web_host), 48_000);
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

    // 1. FamiliarWasm plugin loads via SummonerWebBridge
    core.submit(
        CoreCommand::LoadPlugin(PluginSpec {
            id: "familiar:gain".into(),
            format: PluginFormat::FamiliarWasm,
        }),
        budget,
    )
    .unwrap();

    // 2. Native-only VST3 without CompanionBridge returns CoreError::Unsupported without halting engine
    let err = core
        .submit(
            CoreCommand::LoadPlugin(PluginSpec {
                id: "vst3:native-only".into(),
                format: PluginFormat::Vst3,
            }),
            budget,
        )
        .unwrap_err();
    assert!(matches!(err, CoreError::Unsupported { .. }));

    // 3. Render deterministic audio from GrimoireCore and process through Familiar GainProcessor (param 0 = 0.25)
    core.submit(
        CoreCommand::Play {
            activation_frame: 0,
            tone_hz: 440.0,
        },
        budget,
    )
    .unwrap();

    let mut dry = [0.0f32; 256];
    core.render_block(&mut dry);
    assert!(dry.iter().any(|&s| s.abs() > 0.05));

    let mut proc = GainProcessor::default();
    proc.prepare(48_000, 256);
    proc.set_param(0, 0.25);

    let mut wet_l = [0.0f32; 256];
    let mut wet_r = [0.0f32; 256];
    validate_and_process(
        &mut proc,
        FAMILIAR_ABI_V1,
        &[&dry, &dry],
        &mut [&mut wet_l, &mut wet_r],
        256,
    )
    .unwrap();

    for i in 0..256 {
        assert!(
            (wet_l[i] - dry[i] * 0.25).abs() < 1e-6,
            "sample {i} mismatch: wet={} dry={}",
            wet_l[i],
            dry[i]
        );
        assert_eq!(wet_l[i], wet_r[i]);
    }
}
