//! The auto-worklet positions of `swc_react_native_worklets` 0.4.1, found before React Compiler runs, so that the
//! native build marks each function there with a `'worklet'` directive in the text that the compiler reads.
//!
//! The worklets transform finds a worklet in two ways: a function with a `'worklet'` directive, wherever it is; or
//! a function in an auto-worklet position (the argument of a Reanimated hook, of a gesture builder method, of a
//! layout animation's `withCallback`), which it marks with the directive first. In some positions it follows a name
//! to its function; in a `withCallback` argument it does not. React Compiler can move a function out of its
//! position: into a memo temporary (`t0 = (f) => …`, then `withCallback(t0)`), or into a module-level `_temp`.
//! After that move the transform no longer sees the position. With the directive written before the compiler
//! runs, the function is a worklet by its directive wherever the compiler puts it.
//!
//! The crate does not export its detection (`autoworkletization.rs` is a private module), so this file copies it
//! with no change of behaviour. The copied code is under the MIT licence of the crate and of the Software Mansion
//! plugin that it ports: the copyright and permission notice is in `crates/ferrobase-build/LICENSE-swc_react_native_worklets`.
//! The copy:
//! - `autoworkletization.rs`: `Callbacks`, `collect`, `collect_argument`, `effective_callee`, `callee_name`,
//!   `has_optional_chain`, the `visit_call_expr` of `Callbacks`; the `DirectiveInjector` becomes [`Edits`], which
//!   gives text insertions in place of an edit of the tree;
//! - `referenced_worklets.rs`: `Definitions`, `Shape`, `Property`, `assignment_ids`;
//! - `hooks.rs`: the tables (`function_hooks`, `is_object_hook`, `GESTURE_BUILDER_METHODS`, `GESTURE_OBJECTS`,
//!   `LAYOUT_ANIM_CALLBACKS`, `LAYOUT_ANIMATIONS`, `LAYOUT_ANIM_CHAINABLE`);
//! - `gestures.rs`: `contains_gesture_obj`, `is_gesture_obj`, `is_layout_anim_chain`;
//! - `ast.rs`: `member_property`; `directives.rs`: `string_statement`, `has_directive`.
//!
//! The table test `worklet_directives_match_the_transform` (tests/native_swc.rs) pins the copy to the real
//! transform: for each input, the transform's output on the marked text is its output on the source.
//!
//! At a version change of `swc_react_native_worklets`:
//! 1. Diff `src/hooks.rs`, `src/gestures.rs`, `src/autoworkletization.rs`, `src/referenced_worklets.rs` and
//!    `src/directives.rs` of the new version against the old one, and apply each change here. The gate of the
//!    worklets pass ([`may_have_sites`]) reads the same tables: a new kind of position needs its words there too.
//! 2. Read the order of the passes in `WorkletsVisitor::visit_mut_module` and `visit_mut_script`
//!    (`src/worklet_pass.rs`): the resolver, then `Definitions`, then `add_directives_to_known_callbacks`, after the
//!    file directive and the worklet classes. A new pass before the detection must be here too.
//! 3. Add a row to the table test for each new position, then run it.
//! 4. Update the version in the first line of this header, the commit in the licence file, and `STEP_VERSION`
//!    (`react_compiler/cache.rs`; its test says how).
//!
//! Positions and whether the transform follows a name there (`follow`):
//! - a function hook's callback argument (`useAnimatedStyle(cb)`, `withTiming(v, c, cb)`, `runOnUI(cb)`, …): yes;
//! - an object hook's object (`useAnimatedScrollHandler({ onScroll })`, `usePanGesture({ … })`): yes, and a
//!   property value is followed;
//! - a gesture builder method's arguments (`Gesture.Pan().onUpdate(cb)`): yes;
//! - a layout animation's `withCallback` arguments (`FadeIn.duration(ms).withCallback(cb)`): no;
//! - through a name bound more than once (`let t0; t0 = cb`): the last function or object assigned, and no name
//!   below it.
use std::collections::{HashMap, HashSet};

use swc_common::{BytePos, Span, Spanned};
use swc_ecma_ast::{
    ArrowExpr, ArrowFunctionBody, AssignExpr, AssignPatProp, AssignTarget, BindingIdent, CallExpr, Callee, Expr, ExprOrSpread, FnDecl,
    Function, FunctionBody, Id, Lit, MemberExpr, MemberProp, Pat, Program, Prop, PropOrSpread, Stmt, UpdateExpr, VarDeclarator,
};
use swc_ecma_visit::{Visit, VisitWith};

/// The text insertions that mark each function in an auto-worklet position with a `'worklet'` directive:
/// `(offset from the file's start, text)`, sorted by offset. `read` is the program as the transform reads it
/// (resolved, with no TypeScript); `source` is the program as parsed, whose spans give the places in the text (a
/// type assertion `x as T` is part of an arrow's expression body there, and not in `read`). `start` is the file's
/// first position. A spread in an object hook's object is the transform's own error; it marks nothing here.
pub(crate) fn directive_edits(read: &Program, source: &Program, start: BytePos) -> Vec<(usize, &'static str)> {
    let mut definitions = Definitions::default();
    read.visit_with(&mut definitions);
    let mut callbacks = Callbacks { definitions: &definitions, sites: HashSet::new() };
    read.visit_with(&mut callbacks);
    let mut edits = Edits { sites: &callbacks.sites, start, edits: Vec::new() };
    source.visit_with(&mut edits);
    let mut edits = edits.edits;
    edits.sort_by_key(|(at, _)| *at);
    edits
}

// hooks.rs

/// Hooks whose argument positions (0-indexed) hold worklet callbacks. `(hookName, argPositions)`.
const FUNCTION_HOOKS: &[(&str, &[usize])] = &[
    ("useFrameCallback", &[0]),
    ("useAnimatedStyle", &[0]),
    ("useAnimatedProps", &[0]),
    ("createAnimatedPropAdapter", &[0]),
    ("useDerivedValue", &[0]),
    ("useAnimatedScrollHandler", &[0]),
    ("useAnimatedReaction", &[0, 1]),
    ("withTiming", &[2, 3]),
    ("withSpring", &[2, 3]),
    ("withDecay", &[1]),
    ("withRepeat", &[3]),
    ("runOnUI", &[0]),
    ("executeOnUIRuntimeSync", &[0]),
    ("scheduleOnUI", &[0]),
    ("runOnUISync", &[0]),
    ("runOnUIAsync", &[0]),
    ("runOnRuntime", &[1]),
    ("runOnRuntimeSync", &[1]),
    ("runOnRuntimeAsync", &[1]),
    ("scheduleOnRuntime", &[1]),
    ("runOnRuntimeSyncWithId", &[1]),
    ("scheduleOnRuntimeWithId", &[1]),
];

/// Whether `code` can hold an auto-worklet position, by its words (runs of `[A-Za-z0-9_$]`): a function hook or an
/// object hook name; a gesture builder method with the words `Gesture` and a gesture object; or `withCallback` with a
/// layout animation. The gate of the worklets pass reads it (`swc::needs_worklets`): the transform marks no function
/// in a text with none of these words, so a file that it refuses gets no change from the pass. A word in a string or
/// a comment counts too: the gate takes more files than the transform marks, never fewer.
pub(crate) fn may_have_sites(code: &str) -> bool {
    let (mut gesture_method, mut gesture, mut gesture_object, mut callback, mut animation) = (false, false, false, false, false);
    for word in code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')) {
        if word.is_empty() {
            continue;
        }
        if FUNCTION_HOOKS.iter().any(|(hook, _)| *hook == word) || is_object_hook(word) {
            return true;
        }
        gesture_method |= GESTURE_BUILDER_METHODS.contains(&word);
        gesture |= word == "Gesture";
        gesture_object |= GESTURE_OBJECTS.contains(&word);
        callback |= LAYOUT_ANIM_CALLBACKS.contains(&word);
        animation |= LAYOUT_ANIMATIONS.contains(&word);
        if (gesture_method && gesture && gesture_object) || (callback && animation) {
            return true;
        }
    }
    false
}

/// Hooks whose worklet argument is an object literal of handlers.
fn is_object_hook(name: &str) -> bool {
    matches!(
        name,
        "useAnimatedScrollHandler"
            | "useTapGesture"
            | "usePanGesture"
            | "usePinchGesture"
            | "useRotationGesture"
            | "useFlingGesture"
            | "useLongPressGesture"
            | "useNativeGesture"
            | "useManualGesture"
            | "useHoverGesture"
    )
}

/// `Gesture.X()` builder methods whose callbacks are worklets.
const GESTURE_BUILDER_METHODS: &[&str] = &[
    "onBegin",
    "onStart",
    "onEnd",
    "onFinalize",
    "onUpdate",
    "onChange",
    "onTouchesDown",
    "onTouchesMove",
    "onTouchesUp",
    "onTouchesCancelled",
];

/// Names reachable as `Gesture.X()` that build a gesture.
const GESTURE_OBJECTS: &[&str] = &[
    "Tap",
    "Pan",
    "Pinch",
    "Rotation",
    "Fling",
    "LongPress",
    "ForceTouch",
    "Native",
    "Manual",
    "Race",
    "Simultaneous",
    "Exclusive",
    "Hover",
];

/// Layout-animation chain methods that take a worklet callback.
const LAYOUT_ANIM_CALLBACKS: &[&str] = &["withCallback"];

/// Reanimated's layout animations and transitions.
const LAYOUT_ANIMATIONS: &[&str] = &[
    "BounceIn",
    "BounceInDown",
    "BounceInLeft",
    "BounceInRight",
    "BounceInUp",
    "BounceOut",
    "BounceOutDown",
    "BounceOutLeft",
    "BounceOutRight",
    "BounceOutUp",
    "FadeIn",
    "FadeInDown",
    "FadeInLeft",
    "FadeInRight",
    "FadeInUp",
    "FadeOut",
    "FadeOutDown",
    "FadeOutLeft",
    "FadeOutRight",
    "FadeOutUp",
    "FlipInEasyX",
    "FlipInEasyY",
    "FlipInXDown",
    "FlipInXUp",
    "FlipInYLeft",
    "FlipInYRight",
    "FlipOutEasyX",
    "FlipOutEasyY",
    "FlipOutXDown",
    "FlipOutXUp",
    "FlipOutYLeft",
    "FlipOutYRight",
    "LightSpeedInLeft",
    "LightSpeedInRight",
    "LightSpeedOutLeft",
    "LightSpeedOutRight",
    "PinwheelIn",
    "PinwheelOut",
    "RollInLeft",
    "RollInRight",
    "RollOutLeft",
    "RollOutRight",
    "RotateInDownLeft",
    "RotateInDownRight",
    "RotateInUpLeft",
    "RotateInUpRight",
    "RotateOutDownLeft",
    "RotateOutDownRight",
    "RotateOutUpLeft",
    "RotateOutUpRight",
    "SlideInDown",
    "SlideInLeft",
    "SlideInRight",
    "SlideInUp",
    "SlideOutDown",
    "SlideOutLeft",
    "SlideOutRight",
    "SlideOutUp",
    "StretchInX",
    "StretchInY",
    "StretchOutX",
    "StretchOutY",
    "ZoomIn",
    "ZoomInDown",
    "ZoomInEasyDown",
    "ZoomInEasyUp",
    "ZoomInLeft",
    "ZoomInRight",
    "ZoomInRotate",
    "ZoomInUp",
    "ZoomOut",
    "ZoomOutDown",
    "ZoomOutEasyDown",
    "ZoomOutEasyUp",
    "ZoomOutLeft",
    "ZoomOutRight",
    "ZoomOutRotate",
    "ZoomOutUp",
    "Layout",
    "LinearTransition",
    "SequencedTransition",
    "FadingTransition",
    "JumpingTransition",
    "CurvedTransition",
    "EntryExitTransition",
];

/// Methods callable on a layout-animation chain.
const LAYOUT_ANIM_CHAINABLE: &[&str] = &[
    "build",
    "duration",
    "delay",
    "getDuration",
    "randomDelay",
    "getDelay",
    "getDelayFunction",
    "easing",
    "rotate",
    "springify",
    "damping",
    "mass",
    "stiffness",
    "overshootClamping",
    "energyThreshold",
    "restDisplacementThreshold",
    "restSpeedThreshold",
    "withInitialValues",
    "getAnimationAndConfig",
    "easingX",
    "easingY",
    "easingWidth",
    "easingHeight",
    "entering",
    "exiting",
    "reverse",
];

// ast.rs, directives.rs

fn member_property(member: &MemberExpr) -> Option<&str> {
    match &member.prop {
        MemberProp::Ident(id) => Some(&id.sym),
        MemberProp::Computed(computed) => match &*computed.expr {
            Expr::Ident(id) => Some(&id.sym),
            _ => None,
        },
        MemberProp::PrivateName(_) => None,
    }
}

fn string_statement(stmt: &Stmt) -> Option<&str> {
    let Stmt::Expr(stmt) = stmt else { return None };
    let Expr::Lit(Lit::Str(value)) = &*stmt.expr else { return None };
    value.value.as_str()
}

fn has_directive(body: &FunctionBody, value: &str) -> bool {
    body.stmts.iter().take_while(|stmt| string_statement(stmt).is_some()).any(|stmt| string_statement(stmt) == Some(value))
}

// gestures.rs

fn contains_gesture_obj(obj: &Expr, depth: u32) -> bool {
    if depth == 0 {
        return false;
    }
    if is_gesture_obj(obj) {
        return true;
    }
    if let Expr::Call(call) = obj
        && let Callee::Expr(callee) = &call.callee
        && let Expr::Member(member) = callee.as_ref()
    {
        return contains_gesture_obj(&member.obj, depth - 1);
    }
    false
}

fn is_gesture_obj(expr: &Expr) -> bool {
    if let Expr::Call(call) = expr
        && let Callee::Expr(callee) = &call.callee
        && let Expr::Member(member) = callee.as_ref()
        && let Expr::Ident(obj) = member.obj.as_ref()
        && obj.sym.as_ref() == "Gesture"
    {
        return member_property(member).is_some_and(|name| GESTURE_OBJECTS.contains(&name));
    }
    false
}

fn is_layout_anim_chain(expr: &Expr, depth: u32) -> bool {
    if depth == 0 {
        return false;
    }
    match expr {
        Expr::Ident(id) => LAYOUT_ANIMATIONS.contains(&id.sym.as_ref()),
        Expr::New(new_expr) => {
            if let Expr::Ident(id) = new_expr.callee.as_ref() {
                LAYOUT_ANIMATIONS.contains(&id.sym.as_ref())
            } else {
                false
            }
        }
        Expr::Call(call) => {
            if let Callee::Expr(callee) = &call.callee
                && let Expr::Member(member) = callee.as_ref()
                && member_property(member).is_some_and(|name| LAYOUT_ANIM_CHAINABLE.contains(&name))
            {
                return is_layout_anim_chain(&member.obj, depth - 1);
            }
            false
        }
        _ => false,
    }
}

// referenced_worklets.rs

#[derive(Clone)]
enum Shape {
    Function(Span),
    Object(Vec<Property>),
    Alias(Id),
}

#[derive(Clone)]
enum Property {
    Method(Span),
    Value(Shape),
    /// A spread element: the transform reports an error for it, and marks nothing for it.
    Unsupported,
}

/// What the module binds: the names of hand-written worklets, function declarations, declarators, assignments and
/// the names bound more than once.
#[derive(Default)]
struct Definitions {
    hand_written: HashSet<Id>,
    function_declarations: HashMap<Id, Span>,
    declarators: HashMap<Id, Shape>,
    assignments: HashMap<Id, Vec<Shape>>,
    rebound: HashSet<Id>,
    declarations: HashSet<Id>,
}

impl Definitions {
    fn describe(expr: &Expr) -> Option<Shape> {
        match expr {
            Expr::Paren(expr) => Self::describe(&expr.expr),
            Expr::TsAs(expr) => Self::describe(&expr.expr),
            Expr::TsNonNull(expr) => Self::describe(&expr.expr),
            Expr::Fn(expr) => Some(Shape::Function(expr.function.span)),
            Expr::Arrow(expr) => Some(Shape::Function(expr.span)),
            Expr::Ident(id) => Some(Shape::Alias(id.to_id())),
            Expr::Object(obj) => Some(Shape::Object(
                obj.props
                    .iter()
                    .filter_map(|prop| match prop {
                        PropOrSpread::Spread(_) => Some(Property::Unsupported),
                        PropOrSpread::Prop(prop) => match &**prop {
                            Prop::Method(method) => Some(Property::Method(method.function.span)),
                            Prop::Getter(method) => Some(Property::Method(method.function.span)),
                            Prop::Setter(method) => Some(Property::Method(method.function.span)),
                            Prop::KeyValue(prop) => Self::describe(&prop.value).map(Property::Value),
                            Prop::Shorthand(id) => Some(Property::Value(Shape::Alias(id.to_id()))),
                            Prop::Assign(_) => None,
                        },
                    })
                    .collect(),
            )),
            _ => None,
        }
    }
}

impl Visit for Definitions {
    fn visit_binding_ident(&mut self, id: &BindingIdent) {
        if !self.declarations.insert(id.to_id()) {
            self.rebound.insert(id.to_id());
        }
    }
    fn visit_member_expr(&mut self, member: &MemberExpr) {
        member.visit_children_with(self);
        if member_property(member) == Some("__workletHash")
            && let Expr::Ident(id) = &*member.obj
        {
            self.hand_written.insert(id.to_id());
        }
    }
    fn visit_fn_decl(&mut self, function: &FnDecl) {
        function.visit_children_with(self);
        self.function_declarations.insert(function.ident.to_id(), function.function.span);
    }
    fn visit_var_declarator(&mut self, declarator: &VarDeclarator) {
        declarator.visit_children_with(self);
        if let (Pat::Ident(id), Some(shape)) = (&declarator.name, declarator.init.as_deref().and_then(Self::describe)) {
            self.declarators.insert(id.to_id(), shape);
        }
    }
    fn visit_assign_expr(&mut self, assignment: &AssignExpr) {
        assignment.visit_children_with(self);
        for id in assignment_ids(&assignment.left) {
            self.rebound.insert(id.clone());
            if let Some(shape) = Self::describe(&assignment.right) {
                self.assignments.entry(id).or_default().push(shape);
            }
        }
    }
    fn visit_update_expr(&mut self, update: &UpdateExpr) {
        update.visit_children_with(self);
        if let Expr::Ident(id) = &*update.arg {
            self.rebound.insert(id.to_id());
        }
    }
}

fn assignment_ids(target: &AssignTarget) -> Vec<Id> {
    struct Collector(Vec<Id>);
    impl Visit for Collector {
        fn visit_binding_ident(&mut self, id: &BindingIdent) {
            self.0.push(id.to_id());
        }
        fn visit_assign_pat_prop(&mut self, prop: &AssignPatProp) {
            self.0.push(prop.key.to_id());
        }
        fn visit_member_expr(&mut self, _: &MemberExpr) {}
        fn visit_expr(&mut self, _: &Expr) {}
    }
    let mut collector = Collector(Vec::new());
    target.visit_with(&mut collector);
    collector.0
}

// autoworkletization.rs

#[derive(Clone, Copy)]
struct Kinds {
    function: bool,
    object: bool,
}
const FUNCTION: Kinds = Kinds { function: true, object: false };
const BOTH: Kinds = Kinds { function: true, object: true };

/// The functions in auto-worklet positions (their spans).
struct Callbacks<'a> {
    definitions: &'a Definitions,
    sites: HashSet<Span>,
}

impl Callbacks<'_> {
    fn collect(&mut self, shape: &Shape, kinds: Kinds, follow_bindings: bool, seen: &mut HashSet<Id>) {
        match shape {
            Shape::Function(span) if kinds.function => {
                self.sites.insert(*span);
            }
            Shape::Object(properties) if kinds.object => {
                for property in properties {
                    match property {
                        Property::Method(span) => {
                            self.sites.insert(*span);
                        }
                        Property::Value(value) => self.collect(value, FUNCTION, true, seen),
                        Property::Unsupported => {}
                    }
                }
            }
            Shape::Alias(id) if follow_bindings => {
                if !seen.insert(id.clone()) || self.definitions.hand_written.contains(id) {
                    return;
                }
                if kinds.function
                    && let Some(span) = self.definitions.function_declarations.get(id)
                {
                    self.sites.insert(*span);
                    return;
                }
                if self.definitions.rebound.contains(id) {
                    if let Some(shape) =
                        self.definitions.assignments.get(id).and_then(|shapes| shapes.iter().rev().find(|shape| has_shape(shape, kinds)))
                    {
                        self.collect(shape, kinds, false, seen);
                    }
                } else if let Some(shape) = self.definitions.declarators.get(id) {
                    self.collect(shape, kinds, true, seen);
                }
            }
            _ => {}
        }
    }

    fn collect_argument(&mut self, arg: &ExprOrSpread, kinds: Kinds, follow: bool) {
        if arg.spread.is_none()
            && let Some(shape) = Definitions::describe(&arg.expr)
        {
            self.collect(&shape, kinds, follow, &mut HashSet::new());
        }
    }
}

fn has_shape(shape: &Shape, kinds: Kinds) -> bool {
    match shape {
        Shape::Function(_) => kinds.function,
        Shape::Object(_) => kinds.object,
        Shape::Alias(_) => false,
    }
}

fn effective_callee(expr: &Expr) -> &Expr {
    match expr {
        Expr::Paren(expr) => effective_callee(&expr.expr),
        Expr::Seq(sequence) => sequence.exprs.last().map_or(expr, |expr| effective_callee(expr)),
        _ => expr,
    }
}

fn callee_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Ident(id) => Some(&id.sym),
        Expr::Member(member) => member_property(member),
        _ => None,
    }
}

fn has_optional_chain(expr: &Expr) -> bool {
    match expr {
        Expr::OptChain(_) => true,
        Expr::Paren(expr) => has_optional_chain(&expr.expr),
        Expr::Member(member) => has_optional_chain(&member.obj),
        Expr::Call(call) => matches!(&call.callee, Callee::Expr(expr) if has_optional_chain(expr)),
        _ => false,
    }
}

impl Visit for Callbacks<'_> {
    fn visit_call_expr(&mut self, call: &CallExpr) {
        call.visit_children_with(self);
        let Callee::Expr(callee) = &call.callee else { return };
        if has_optional_chain(callee) {
            return;
        }
        let callee = effective_callee(callee);
        if let Some(name) = callee_name(callee) {
            let function = FUNCTION_HOOKS.iter().find(|(hook, _)| *hook == name);
            let object = is_object_hook(name);
            if function.is_some() || object {
                let indices = function.map_or(&[0][..], |(_, indices)| *indices);
                for arg in indices.iter().filter_map(|index| call.args.get(*index)) {
                    self.collect_argument(arg, Kinds { function: function.is_some(), object }, true);
                }
            }
        }
        if let Expr::Member(member) = callee {
            if member_property(member).is_some_and(|name| GESTURE_BUILDER_METHODS.contains(&name)) && contains_gesture_obj(&member.obj, 64)
            {
                for arg in &call.args {
                    self.collect_argument(arg, BOTH, true);
                }
            }
            if member_property(member).is_some_and(|name| LAYOUT_ANIM_CALLBACKS.contains(&name)) && is_layout_anim_chain(&member.obj, 64) {
                for arg in &call.args {
                    self.collect_argument(arg, FUNCTION, false);
                }
            }
        }
    }
}

/// The insertions of the directives, as the transform's `DirectiveInjector` adds them: a function's body gets
/// `'worklet';` first, unless it has the directive; an arrow with an expression body gets a block that returns the
/// expression.
struct Edits<'a> {
    sites: &'a HashSet<Span>,
    start: BytePos,
    edits: Vec<(usize, &'static str)>,
}

impl Edits<'_> {
    fn offset(&self, at: BytePos) -> usize {
        // A `u32` offset in the file always fits a `usize` on the supported targets (64-bit).
        (at.0 - self.start.0) as usize
    }

    fn block(&mut self, body: &FunctionBody) {
        if !has_directive(body, "worklet") {
            // After the `{` of the block.
            self.edits.push((self.offset(body.span.lo) + 1, "'worklet';"));
        }
    }
}

impl Visit for Edits<'_> {
    fn visit_function(&mut self, function: &Function) {
        if self.sites.contains(&function.span)
            && let Some(body) = &function.body
        {
            self.block(body);
        }
        function.visit_children_with(self);
    }
    fn visit_arrow_expr(&mut self, arrow: &ArrowExpr) {
        if self.sites.contains(&arrow.span) {
            match &*arrow.body {
                ArrowFunctionBody::FunctionBody(body) => self.block(body),
                ArrowFunctionBody::Expr(expr) => {
                    let span = expr.span();
                    self.edits.push((self.offset(span.lo), "{'worklet';return "));
                    self.edits.push((self.offset(span.hi), "}"));
                }
            }
        }
        arrow.visit_children_with(self);
    }
}

#[cfg(test)]
mod tests {
    use super::may_have_sites;

    #[test]
    fn a_word_is_a_whole_run_of_identifier_characters() {
        assert!(may_have_sites("x=useAnimatedStyle(f)"));
        assert!(may_have_sites("R.runOnUI(f)"));
        assert!(!may_have_sites("$useAnimatedStyle(f)"));
        assert!(!may_have_sites("useAnimatedStyle$(f)"));
        assert!(!may_have_sites("_runOnUI(f)"));
        assert!(!may_have_sites("runOnUI_(f)"));
        assert!(!may_have_sites("myuseAnimatedStyle(f)"));
        assert!(may_have_sites("Gesture.Pan().onUpdate(f)"));
        assert!(!may_have_sites("Gesture.Pan().xonUpdate(f)"));
        assert!(!may_have_sites("Gesture.Pan$().onUpdate(f)"));
        assert!(!may_have_sites("_Gesture.Pan().onUpdate(f)"));
        assert!(may_have_sites("FadeIn.withCallback(f)"));
        assert!(!may_have_sites("FadeIn.withCallback_(f)"));
        assert!(!may_have_sites(""));
    }

    #[test]
    fn a_gesture_needs_all_three_words_and_an_animation_both() {
        assert!(!may_have_sites("Gesture.Pan()"));
        assert!(!may_have_sites("Other.Pan().onUpdate(f)"));
        assert!(!may_have_sites("Gesture.Other().onUpdate(f)"));
        // The words may come in any order and anywhere in the text.
        assert!(may_have_sites("x.onEnd(f)\nconst g = Gesture\nTap"));
        assert!(!may_have_sites("withCallback(f)"));
        assert!(!may_have_sites("FadeIn.duration(1)"));
        assert!(may_have_sites("LinearTransition\nwithCallback"));
    }
}
