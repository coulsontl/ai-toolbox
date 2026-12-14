//! Command attribute macro bridging Tauri IPC and the headless JSON-RPC server.
//!
//! `#[ai_toolbox_rpc_macros::command]` replaces `#[tauri::command]` on command
//! functions:
//!
//! * With the consuming crate's `desktop` feature enabled, the original function
//!   receives `#[tauri::command(...)]` with the same attribute arguments, so the
//!   native desktop IPC wrapper is byte-for-byte the Tauri-generated one.
//! * With the consuming crate's `headless` feature enabled, a companion
//!   `__rpc_<fn_name>(app: &crate::host::AppHandle, args: serde_json::Value)`
//!   function is generated. It extracts ordinary parameters from the JSON object
//!   using Tauri v2's argument-name rules (camelCase by default, `snake_case`
//!   when requested via `rename_all`), injects `State<'_, T>` parameters from
//!   `app.state::<T>()` and `AppHandle` parameters from `app.clone()`, and
//!   converts `Result<T, E>` / direct `T` / `()` return values to JSON.
//!
//! The companion function is deliberately gated by `#[cfg(feature = "headless")]`
//! so desktop builds carry no extra code or stack usage.

use heck::{ToLowerCamelCase, ToSnakeCase};
use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{
    ext::IdentExt,
    parse::{Parse, ParseStream, Parser as _},
    parse_quote,
    punctuated::Punctuated,
    spanned::Spanned,
    Attribute, Expr, ExprLit, FnArg, GenericArgument, ItemFn, Lit, Meta, Pat, PatType,
    PathArguments, ReturnType, Token, Type, Visibility,
};

#[proc_macro_attribute]
pub fn command(attributes: TokenStream, item: TokenStream) -> TokenStream {
    match expand_command(attributes.into(), item.into()) {
        Ok(expanded) => expanded.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ArgumentCase {
    Camel,
    Snake,
}

enum CommandAttrItem {
    Meta(Meta),
    Async,
}

impl Parse for CommandAttrItem {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if input.peek(Token![async]) {
            input.parse::<Token![async]>()?;
            return Ok(Self::Async);
        }
        Ok(Self::Meta(input.parse()?))
    }
}

/// Validate the attribute arguments mirroring Tauri v2's `#[tauri::command(...)]`
/// options, and return the argument-key convention used by the RPC bridge.
fn parse_command_attributes(attributes: &TokenStream2) -> syn::Result<ArgumentCase> {
    let items =
        Punctuated::<CommandAttrItem, Token![,]>::parse_terminated.parse2(attributes.clone())?;
    let mut argument_case = ArgumentCase::Camel;

    for item in items {
        match item {
            CommandAttrItem::Async => {}
            CommandAttrItem::Meta(Meta::NameValue(name_value)) => {
                if name_value.path.is_ident("rename_all") {
                    let Expr::Lit(ExprLit {
                        lit: Lit::Str(value),
                        ..
                    }) = &name_value.value
                    else {
                        return Err(syn::Error::new(
                            name_value.value.span(),
                            "expected string literal for rename_all",
                        ));
                    };
                    argument_case = match value.value().as_str() {
                        "camelCase" => ArgumentCase::Camel,
                        "snake_case" => ArgumentCase::Snake,
                        _ => {
                            return Err(syn::Error::new(
                                value.span(),
                                "expected \"camelCase\" or \"snake_case\"",
                            ));
                        }
                    };
                } else if name_value.path.is_ident("rename") || name_value.path.is_ident("root") {
                    if !matches!(
                        &name_value.value,
                        Expr::Lit(ExprLit {
                            lit: Lit::Str(_),
                            ..
                        })
                    ) {
                        return Err(syn::Error::new(
                            name_value.value.span(),
                            "expected string literal",
                        ));
                    }
                } else {
                    return Err(syn::Error::new(
                        name_value.path.span(),
                        "unsupported command attribute; expected one of `rename_all`, `rename`, `root`, `async`",
                    ));
                }
            }
            CommandAttrItem::Meta(Meta::List(list)) => {
                return Err(syn::Error::new(list.span(), "unexpected list input"));
            }
            CommandAttrItem::Meta(Meta::Path(path)) => {
                return Err(syn::Error::new(
                    path.span(),
                    "unexpected input, expected one of `rename_all`, `rename`, `root`, `async`",
                ));
            }
        }
    }

    Ok(argument_case)
}

enum Parameter {
    State(Type),
    AppHandle,
    Json {
        ty: Type,
        primary_key: String,
        fallback_key: Option<String>,
        optional: bool,
    },
}

fn is_option_type(ty: &Type) -> bool {
    match ty {
        Type::Path(type_path) => type_path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Option"),
        Type::Group(group) => is_option_type(&group.elem),
        Type::Paren(paren) => is_option_type(&paren.elem),
        _ => false,
    }
}

fn is_result_type(output: &ReturnType) -> bool {
    let ReturnType::Type(_, ty) = output else {
        return false;
    };
    type_is_result(ty)
}

fn type_is_result(ty: &Type) -> bool {
    match ty {
        Type::Path(type_path) => type_path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Result"),
        Type::Group(group) => type_is_result(&group.elem),
        Type::Paren(paren) => type_is_result(&paren.elem),
        _ => false,
    }
}

fn classify_parameter(pat_type: &PatType, argument_case: ArgumentCase) -> syn::Result<Parameter> {
    let ident = match pat_type.pat.as_ref() {
        Pat::Ident(pat_ident) => pat_ident.ident.clone(),
        other => {
            return Err(syn::Error::new(
                other.span(),
                "command parameters must be simple identifiers",
            ));
        }
    };
    let ty = pat_type.ty.as_ref();

    if let Type::Path(type_path) = ty {
        if let Some(segment) = type_path.path.segments.last() {
            if segment.ident == "State" {
                if let PathArguments::AngleBracketed(arguments) = &segment.arguments {
                    if let Some(state_type) = arguments.args.iter().find_map(|argument| {
                        if let GenericArgument::Type(state_type) = argument {
                            Some(state_type.clone())
                        } else {
                            None
                        }
                    }) {
                        return Ok(Parameter::State(state_type));
                    }
                }
                return Err(syn::Error::new(
                    ty.span(),
                    "State parameters must name their managed state type, e.g. `State<'_, T>`",
                ));
            }
            if segment.ident == "AppHandle" {
                return Ok(Parameter::AppHandle);
            }
        }
    }

    let raw_name = ident.unraw().to_string();
    let camel_case_key = raw_name.to_lower_camel_case();
    let snake_case_key = raw_name.to_snake_case();
    let (primary_key, fallback_key) = match argument_case {
        ArgumentCase::Camel => (
            camel_case_key.clone(),
            (snake_case_key != camel_case_key).then_some(snake_case_key),
        ),
        ArgumentCase::Snake => (
            snake_case_key.clone(),
            (camel_case_key != snake_case_key).then_some(camel_case_key),
        ),
    };

    Ok(Parameter::Json {
        ty: ty.clone(),
        primary_key,
        fallback_key,
        optional: is_option_type(ty),
    })
}

fn expand_command(attributes: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let argument_case = parse_command_attributes(&attributes)?;
    let function = syn::parse2::<ItemFn>(item)?;

    if function.sig.unsafety.is_some() {
        return Err(syn::Error::new(
            function.sig.unsafety.span(),
            "unsafe command functions are not supported",
        ));
    }

    let function_ident = &function.sig.ident;
    let helper_ident = format_ident!("__rpc_{}", function_ident.unraw());
    let helper_visibility: Visibility = match &function.vis {
        Visibility::Inherited => parse_quote!(pub(crate)),
        visibility => visibility.clone(),
    };

    let mut inline_bindings = Vec::new();
    let mut call_arguments = Vec::new();

    for input in &function.sig.inputs {
        let FnArg::Typed(pat_type) = input else {
            return Err(syn::Error::new(
                input.span(),
                "unable to use self as a command function parameter",
            ));
        };

        match classify_parameter(pat_type, argument_case)? {
            Parameter::State(state_type) => {
                call_arguments.push(quote!(app.state::<#state_type>()));
            }
            Parameter::AppHandle => {
                call_arguments.push(quote!(::core::clone::Clone::clone(app)));
            }
            Parameter::Json {
                ty,
                primary_key,
                fallback_key,
                optional,
            } => {
                let binding_ident = format_ident!("__rpc_arg_{}", inline_bindings.len());
                let lookup = match fallback_key {
                    Some(fallback_key) => quote!(
                        __rpc_args
                            .get(#primary_key)
                            .or_else(|| __rpc_args.get(#fallback_key))
                    ),
                    None => quote!(__rpc_args.get(#primary_key)),
                };
                let missing_value = if optional {
                    quote!(::core::option::Option::None)
                } else {
                    quote!(
                        return ::core::result::Result::Err(::std::format!(
                            "missing required argument `{}`",
                            #primary_key
                        ))
                    )
                };

                inline_bindings.push(quote! {
                    let #binding_ident: #ty = match #lookup {
                        ::core::option::Option::Some(__rpc_value) => {
                            ::serde_json::from_value::<#ty>(::core::clone::Clone::clone(__rpc_value))
                                .map_err(|__rpc_error| {
                                    ::std::format!(
                                        "invalid argument `{}`: {}",
                                        #primary_key,
                                        __rpc_error
                                    )
                                })?
                        }
                        ::core::option::Option::None => #missing_value,
                    };
                });
                call_arguments.push(quote!(#binding_ident));
            }
        }
    }

    let invocation = quote!(#function_ident(#(#call_arguments),*));
    let awaited_invocation = if function.sig.asyncness.is_some() {
        quote!(#invocation.await)
    } else {
        invocation
    };
    let serialize_value = quote! {
        ::serde_json::to_value(&__rpc_value)
            .map_err(|__rpc_error| {
                ::std::format!("failed to serialize command result: {}", __rpc_error)
            })
    };
    let result_handling = if is_result_type(&function.sig.output) {
        quote! {
            let __rpc_result = #awaited_invocation;
            let __rpc_value = match __rpc_result {
                ::core::result::Result::Ok(__rpc_value) => __rpc_value,
                ::core::result::Result::Err(__rpc_error) => {
                    return ::core::result::Result::Err(::std::format!("{}", __rpc_error));
                }
            };
            #serialize_value
        }
    } else {
        quote! {
            let __rpc_value = #awaited_invocation;
            #serialize_value
        }
    };

    let cfg_attributes: Vec<&Attribute> = function
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg"))
        .collect();
    let tauri_command_attribute = if attributes.is_empty() {
        quote!(tauri::command)
    } else {
        quote!(tauri::command(#attributes))
    };

    Ok(quote! {
        #[cfg_attr(feature = "desktop", #tauri_command_attribute)]
        #function

        #(#cfg_attributes)*
        #[cfg(feature = "headless")]
        #helper_visibility async fn #helper_ident(
            app: &crate::host::AppHandle,
            args: ::serde_json::Value,
        ) -> ::core::result::Result<::serde_json::Value, ::std::string::String> {
            #[allow(unused_imports)]
            use crate::host::Manager as _;

            let __rpc_args: ::serde_json::Map<
                ::std::string::String,
                ::serde_json::Value,
            > = match args {
                ::serde_json::Value::Object(__rpc_map) => __rpc_map,
                ::serde_json::Value::Null => ::serde_json::Map::new(),
                _ => {
                    return ::core::result::Result::Err(
                        "command arguments must be a JSON object".to_string(),
                    );
                }
            };

            #(#inline_bindings)*
            #result_handling
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    fn expansion_contains(attributes: TokenStream2, item: TokenStream2, needles: &[&str]) -> bool {
        let expanded = expand_command(attributes, item).expect("expansion succeeds");
        let text = expanded.to_string();
        needles.iter().all(|needle| text.contains(needle))
    }

    #[test]
    fn default_argument_case_is_camel_case() {
        assert_eq!(
            parse_command_attributes(&quote!()).unwrap(),
            ArgumentCase::Camel
        );
        assert_eq!(
            parse_command_attributes(&quote!(rename_all = "camelCase")).unwrap(),
            ArgumentCase::Camel
        );
        assert!(expansion_contains(
            quote!(),
            quote!(
                pub fn demo(user_name: String) {}
            ),
            &[
                "cfg_attr (feature = \"desktop\" , tauri :: command)",
                "cfg (feature = \"headless\")",
                "__rpc_demo",
                "\"userName\"",
                "\"user_name\"",
            ],
        ));
    }

    #[test]
    fn snake_case_attribute_is_forwarded_and_used() {
        assert_eq!(
            parse_command_attributes(&quote!(rename_all = "snake_case")).unwrap(),
            ArgumentCase::Snake
        );
        assert!(expansion_contains(
            quote!(rename_all = "snake_case"),
            quote!(
                pub fn demo(user_name: String) {}
            ),
            &[
                "cfg_attr (feature = \"desktop\" , tauri :: command (rename_all = \"snake_case\"))",
                "\"user_name\"",
            ],
        ));
    }

    #[test]
    fn tauri_options_are_accepted_and_unknown_options_rejected() {
        assert!(
            parse_command_attributes(&quote!(async, rename = "greetUser", root = "tauri")).is_ok()
        );
        assert!(parse_command_attributes(&quote!(rename_all = "kebab-case")).is_err());
        assert!(parse_command_attributes(&quote!(unknown = "value")).is_err());
        assert!(parse_command_attributes(&quote!(list(1, 2))).is_err());
    }

    #[test]
    fn state_and_app_handle_parameters_are_injected() {
        assert!(expansion_contains(
            quote!(),
            quote!(
                pub async fn demo(
                    state: tauri::State<'_, MyState>,
                    app: tauri::AppHandle,
                    user_name: String,
                ) -> Result<String, String> {
                    Ok(user_name)
                }
            ),
            &[
                "app . state :: < MyState > ()",
                "Clone :: clone (app)",
                "\"userName\"",
            ],
        ));
    }

    #[test]
    fn option_missing_value_defaults_to_none() {
        assert!(expansion_contains(
            quote!(),
            quote!(
                pub fn demo(note: Option<String>) {}
            ),
            &["Option :: None", "\"note\""],
        ));
    }

    #[test]
    fn result_and_direct_returns_are_handled() {
        assert!(expansion_contains(
            quote!(),
            quote!(
                pub fn demo() -> Result<String, String> {
                    Ok(String::new())
                }
            ),
            &["Result :: Ok", "Result :: Err", "to_value"],
        ));
        assert!(expansion_contains(
            quote!(),
            quote!(
                pub fn demo() -> String {
                    String::new()
                }
            ),
            &["let __rpc_value = demo ()", "to_value"],
        ));
    }
}
