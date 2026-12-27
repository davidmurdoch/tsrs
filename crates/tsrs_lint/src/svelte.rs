//! Svelte runes have a compiler contract that differs from the ambient
//! function signatures. Keep that contract out of the TypeScript checker.
use crate::rule::RuleContext;
use tsrs_ast::{self as ast, Kind, Node, NodeFlags};
use tsrs_checker::Type;
use tsrs_core::P;

fn is_rune(context: &mut RuleContext<'_>, call: P<Node>, name: &str) -> bool {
    if call.kind() != Kind::CallExpression {
        return false;
    }
    let callee = call.as_call_expression().expression;
    let binding = if name == "$state"
        && callee.kind() == Kind::PropertyAccessExpression
        && callee.name().is_some_and(|key| key.text() == "raw")
    {
        callee.as_property_access_expression().expression
    } else {
        callee
    };
    // A local or imported lookalike is an ordinary function.
    binding.kind() == Kind::Identifier
        && binding.text() == name
        && context
            .checker
            .get_symbol_at_location_exported(binding)
            .and_then(|symbol| symbol.value_declaration())
            .and_then(ast::get_source_file_of_node)
            .is_some_and(|file| {
                file.is_declaration_file() && file.file_name().ends_with("/svelte/types/index.d.ts")
            })
}

/// The type annotation defines the component's input contract. Continue
/// visiting the binding elements so an unsafe default is still diagnosed.
pub fn typed_props(context: &mut RuleContext<'_>, declaration: P<Node>) -> bool {
    declaration.type_node().is_some()
        && declaration.name().is_some_and(|name| {
            matches!(name.kind(), Kind::ObjectBindingPattern | Kind::Identifier)
        })
        && context.source_file.original_file_name().ends_with(".svelte")
        && declaration.initializer().is_some_and(|init| {
            init.kind() == Kind::CallExpression
                && init.arguments().is_empty()
                && is_rune(context, init, "$props")
        })
}

/// A derived expression can run again after a write, unlike an ordinary
/// call argument. Preserve refinements established inside the expression.
pub fn reactive_type(context: &mut RuleContext<'_>, node: P<Node>) -> Option<P<Type>> {
    if node.kind() != Kind::Identifier {
        return None;
    }
    let file = context.source_file.original_file_name();
    if !(file.ends_with(".svelte") || file.ends_with(".svelte.ts") || file.ends_with(".svelte.js"))
    {
        return None;
    }
    let mut child = node;
    loop {
        let parent = child.parent()?;
        match parent.kind() {
            Kind::ConditionalExpression
                if parent.as_conditional_expression().condition == child => {}
            Kind::BinaryExpression if parent.as_binary_expression().left == child => {}
            Kind::ParenthesizedExpression | Kind::PrefixUnaryExpression => {}
            Kind::CallExpression if is_rune(context, parent, "$derived") => break,
            _ => return None,
        }
        child = parent;
    }
    let symbol = context.checker.get_symbol_at_location_exported(node)?;
    let decl = symbol.value_declaration()?;
    if decl.kind() != Kind::VariableDeclaration
        || !decl.parent()?.flags().intersects(NodeFlags::Let)
        || !is_rune(context, decl.initializer()?, "$state")
        || !context.checker.is_symbol_assigned(symbol)
    {
        return None;
    }
    Some(context.checker.get_type_of_symbol_exported(symbol))
}

/// A Svelte key consumes its value as an identity. The mapper emits the
/// operand as a standalone statement. Only the statement beginning at
/// the key operand is consumed, never a nested handler or function body.
pub fn is_key_operand(context: &RuleContext<'_>, statement: P<Node>) -> bool {
    let file = context.source_file;
    if !file.original_file_name().ends_with(".svelte") {
        return false;
    }
    let Some(map) = file.span_map() else {
        return false;
    };
    let start = crate::rule::trim_node_range(file, statement).pos;
    let (pos, fidelity) = map.virtual_to_original_position(start);
    fidelity.is_exact()
        && file
            .original_text()
            .get(..pos as usize)
            .is_some_and(|prefix| prefix.trim_end().ends_with("{#key"))
}

/// A template attribute becomes a quoted object property. When the
/// opening quote was generated, the whole property range would include
/// the opening template brace but miss its closing brace. Highlight the
/// authored value instead. Keep the usual range for authored properties.
pub fn assignment_target(context: &RuleContext<'_>, node: P<Node>) -> P<Node> {
    let file = context.source_file;
    if node.kind() == Kind::PropertyAssignment
        && file.original_file_name().ends_with(".svelte")
        && let Some(map) = file.span_map()
        && let Some(value) = node.initializer()
        && let Some(name) = node.name()
        && name.kind() == Kind::StringLiteral
        && !map
            .virtual_to_original_position(crate::rule::trim_node_range(file, name).pos)
            .1
            .is_exact()
        && map
            .virtual_to_original_position(crate::rule::trim_node_range(file, value).pos)
            .1
            .is_exact()
    {
        return value;
    }
    node
}
