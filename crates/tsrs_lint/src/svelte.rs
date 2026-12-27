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
        && declaration.name().is_some_and(|name| name.kind() == Kind::ObjectBindingPattern)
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
