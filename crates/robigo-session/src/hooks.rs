//! Typed hook-layer assembly over [`robigo_rtcore::HooksBuilder`].
//!
//! Replaces piecemeal `let mut h = cx.hooks(); h.foo = ...; cx.install_hooks(h)`
//! mutations with an explicit, composable builder that installs all runtime
//! hook layers (`EvalHooks`, `ConditionHooks`, optional `NativeDllHooks`,
//! optional `WitnessHooks`, and `GettextFn`) in a single typed step.

use robigo_rtcore::{ConditionHooks, Cx, EvalHooks, GettextFn, Hooks, HooksBuilder, NativeDllHooks, WitnessHooks};

/// Typed assembly of all hook layers installed into an isolate at session start.
#[derive(Clone, Copy, Debug)]
pub struct SessionHooks {
    eval: EvalHooks,
    conditions: ConditionHooks,
    native_dll: Option<NativeDllHooks>,
    witness: Option<WitnessHooks>,
    gettext: GettextFn,
}

impl SessionHooks {
    /// Start with `robigo-rt`'s evaluator, condition/dispatch, and gettext
    /// layers (`ref_eval` selects the reference AST evaluator).
    pub const fn for_runtime(ref_eval: bool) -> Self {
        Self {
            eval: robigo_rt::eval_hooks(ref_eval),
            conditions: robigo_rt::condition_hooks(),
            native_dll: None,
            witness: None,
            gettext: robigo_rtbuiltins::errors::gettext_hook,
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
        self.gettext = gettext;
        self
    }

    /// Materialize the assembled [`Hooks`] table.
    pub fn build_hooks(&self) -> Hooks {
        let mut b = HooksBuilder::new().with_eval(self.eval).with_conditions(self.conditions);
        if let Some(dll) = self.native_dll {
            b = b.with_native_dll(dll);
        }
        if let Some(w) = self.witness {
            b = b.with_witness(w);
        }
        b.build()
    }

    /// Install both the assembled [`Hooks`] table and the gettext hook into `cx`.
    pub fn install(&self, cx: &mut Cx) {
        cx.install_hooks(self.build_hooks());
        cx.set_gettext_hook(self.gettext);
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
        cx.update_hooks(|b| {
            b.with_native_dll(NativeDllHooks {
                has_native_symbol: test_has_symbol,
                is_builtin_dll: test_is_builtin_dll,
            })
        });
        assert!(cx.has_native_symbol(b"custom_sym"));
        assert!(cx.is_builtin_dll(b"custom_pkg.so"));
    }
}
