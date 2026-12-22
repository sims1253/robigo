//! Typed hook-layer assembly over [`robigo_rtcore::HooksBuilder`].
//!
//! Composes runtime hook layers (`EvalHooks`, `ConditionHooks`,
//! `NativeDllHooks`, and `WitnessHooks`) onto an isolate's hook table via
//! [`Cx::update_hooks`], and installs the gettext lookup (`GettextFn`, via
//! [`Cx::set_gettext_hook`]) and transactional checkpoint (`CheckpointHooks`,
//! via [`Cx::set_checkpoint_hooks`]) layers, preserving any layers already
//! installed.

use robigo_rtcore::{
    CheckpointHooks, ConditionHooks, Cx, EvalHooks, GettextFn, Hooks, HooksBuilder, NativeDllHooks, WitnessHooks,
};

/// Typed assembly of hook layers installed into an isolate at session start.
///
/// Only layers explicitly attached (`Some`) are updated when [`Self::install`]
/// runs; previously installed layers on the isolate survive unchanged.
#[derive(Clone, Copy, Default)]
pub struct SessionHooks {
    eval: Option<EvalHooks>,
    conditions: Option<ConditionHooks>,
    native_dll: Option<NativeDllHooks>,
    witness: Option<WitnessHooks>,
    gettext: Option<GettextFn>,
    checkpoint: Option<CheckpointHooks>,
}

impl std::fmt::Debug for SessionHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionHooks")
            .field("eval", &self.eval.is_some())
            .field("conditions", &self.conditions.is_some())
            .field("native_dll", &self.native_dll.is_some())
            .field("witness", &self.witness.is_some())
            .field("gettext", &self.gettext.is_some())
            .field("checkpoint", &self.checkpoint.is_some())
            .finish()
    }
}

impl SessionHooks {
    /// Start with an empty overlay that updates only the layers subsequently
    /// attached via `.with_*`.
    pub const fn empty() -> Self {
        Self { eval: None, conditions: None, native_dll: None, witness: None, gettext: None, checkpoint: None }
    }

    /// Start with `robigo-rt`'s evaluator, condition/dispatch, gettext, and
    /// transactional checkpoint layers (`ref_eval` selects the reference AST
    /// evaluator).
    pub fn for_runtime(ref_eval: bool) -> Self {
        Self {
            eval: Some(robigo_rt::eval_hooks(ref_eval)),
            conditions: Some(robigo_rt::condition_hooks()),
            native_dll: None,
            witness: None,
            gettext: Some(robigo_rtbuiltins::errors::gettext_hook),
            checkpoint: Some(robigo_rt::rt_checkpoint_hooks()),
        }
    }

    /// Attach `robigo-rtapi`'s native DLL symbol-lookup hooks.
    pub const fn with_native_dll(mut self, layer: NativeDllHooks) -> Self {
        self.native_dll = Some(layer);
        self
    }

    /// Overlay JIT routing witness hooks.
    pub const fn with_witness(mut self, layer: WitnessHooks) -> Self {
        self.witness = Some(layer);
        self
    }

    /// Override the per-isolate gettext lookup hook.
    pub const fn with_gettext(mut self, gettext: GettextFn) -> Self {
        self.gettext = Some(gettext);
        self
    }

    /// Apply the attached layers onto a [`HooksBuilder`].
    pub fn apply_to_builder(&self, mut b: HooksBuilder) -> HooksBuilder {
        if let Some(eval) = self.eval {
            b = b.with_eval(eval);
        }
        if let Some(cond) = self.conditions {
            b = b.with_conditions(cond);
        }
        if let Some(dll) = self.native_dll {
            b = b.with_native_dll(dll);
        }
        if let Some(w) = self.witness {
            b = b.with_witness(w);
        }
        b
    }

    /// Materialize the assembled [`Hooks`] table over [`Hooks::default`].
    pub fn build_hooks(&self) -> Hooks {
        self.apply_to_builder(HooksBuilder::new()).build()
    }

    /// Merge the attached hook layers into `cx`'s existing table (preserving
    /// layers already installed, such as `robigo-rtapi`'s native-DLL hooks) and
    /// install the gettext and checkpoint hooks when present.
    pub fn install(&self, cx: &mut Cx) {
        cx.update_hooks(|b| self.apply_to_builder(b));
        if let Some(gettext) = self.gettext {
            cx.set_gettext_hook(gettext);
        }
        if let Some(checkpoint) = self.checkpoint {
            cx.set_checkpoint_hooks(Some(checkpoint));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::OwnedIsolate;

    fn test_has_symbol(_: &Cx, name: &[u8]) -> bool {
        name == b"custom_sym"
    }

    fn test_is_builtin_dll(_: &Cx, path: &[u8]) -> bool {
        path == b"custom_pkg.so"
    }

    #[test]
    fn session_hooks_assembles_all_layers() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        assert!(!cx.has_native_symbol(b"custom_sym"));
        assert!(!cx.is_builtin_dll(b"custom_pkg.so"));

        let assembled = SessionHooks::for_runtime(false).with_native_dll(NativeDllHooks {
            has_native_symbol: test_has_symbol,
            is_builtin_dll: test_is_builtin_dll,
        });
        assembled.install(cx);

        assert!(cx.has_native_symbol(b"custom_sym"));
        assert!(!cx.has_native_symbol(b"other_sym"));
        assert!(cx.is_builtin_dll(b"custom_pkg.so"));
    }

    #[test]
    fn hooks_builder_preserves_existing_layers_on_update() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        SessionHooks::for_runtime(false).install(cx);
        let before = cx.hooks();

        SessionHooks::empty()
            .with_native_dll(NativeDllHooks { has_native_symbol: test_has_symbol, is_builtin_dll: test_is_builtin_dll })
            .install(cx);
        let after = cx.hooks();
        assert!(std::ptr::fn_addr_eq(before.eval, after.eval), "the eval layer must survive the update");
        assert!(std::ptr::fn_addr_eq(before.error, after.error), "the condition layer must survive the update");
        assert!(cx.has_native_symbol(b"custom_sym"));
        assert!(cx.is_builtin_dll(b"custom_pkg.so"));

        // Re-installing the runtime layer must also preserve native-DLL hooks.
        SessionHooks::for_runtime(true).install(cx);
        assert!(cx.has_native_symbol(b"custom_sym"));
        assert!(cx.is_builtin_dll(b"custom_pkg.so"));
    }
}
