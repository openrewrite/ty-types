#[allow(dead_code)]
mod protocol;

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use protocol::*;

/// Helper: spawn ty-types, send JSON-RPC requests, collect responses.
fn run_session(requests: &[&str]) -> Vec<serde_json::Value> {
    run_session_lines(requests)
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The response lines of a session, as ty-types wrote them.
fn run_session_lines(requests: &[&str]) -> Vec<String> {
    let binary = env!("CARGO_BIN_EXE_ty-types");

    let mut child = Command::new(binary)
        .arg("--serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn ty-types");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let reader = BufReader::new(stdout);

    // Write all requests
    for req in requests {
        writeln!(stdin, "{req}").unwrap();
    }
    drop(stdin); // close stdin to signal EOF

    // Read all responses
    let responses: Vec<String> = reader.lines().map(|l| l.unwrap()).collect();

    child.wait().unwrap();
    responses
}

/// Helper: create a temp dir with Python files, return the path.
fn create_test_project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in files {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, content).unwrap();
    }
    dir
}

fn initialize_request(project_root: &str, id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "initialize",
        "params": {"projectRoot": project_root},
        "id": id
    })
    .to_string()
}

fn get_types_request(file: &str, id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "getTypes",
        "params": {"file": file},
        "id": id
    })
    .to_string()
}

fn get_type_registry_request(id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "getTypeRegistry",
        "id": id
    })
    .to_string()
}

fn get_read_files_request(id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "getReadFiles",
        "id": id
    })
    .to_string()
}

fn shutdown_request(id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "shutdown",
        "id": id
    })
    .to_string()
}

fn get_library_api_request(root: &str, id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "getLibraryApi",
        "params": {"root": root},
        "id": id
    })
    .to_string()
}

/// `getLibraryApi` over a set of roots. `flags` names the boolean params to set;
/// any omitted flag keeps its default.
fn get_library_api_roots_request(roots: &[&str], flags: &[&str], id: u64) -> String {
    let mut params = serde_json::json!({"roots": roots});
    for flag in flags {
        params[*flag] = serde_json::Value::Bool(true);
    }
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "getLibraryApi",
        "params": params,
        "id": id
    })
    .to_string()
}

#[test]
fn test_initialize_and_shutdown() {
    let dir = create_test_project(&[]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &shutdown_request(99),
    ]);

    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["ok"], true);
    assert_eq!(responses[1]["id"], 99);
}

#[test]
fn test_simple_types() {
    let dir = create_test_project(&[("a.py", "x: int = 42\n")]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("a.py", 2),
        &shutdown_request(99),
    ]);

    assert_eq!(responses.len(), 3);

    let result = &responses[1]["result"];
    let nodes: Vec<NodeInfo> = serde_json::from_value(result["nodes"].clone()).unwrap();
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Should have nodes for x, int, 42
    assert!(
        nodes.len() >= 3,
        "expected at least 3 nodes, got {}",
        nodes.len()
    );

    // Find the int literal node (42)
    let lit_42_node = nodes
        .iter()
        .find(|n| n.node_kind == "ExprNumberLiteral")
        .expect("should have a number literal node");
    let lit_42_type_id = lit_42_node
        .type_id
        .expect("number literal should have a type");

    let lit_42_type = &types[&lit_42_type_id.to_string()];
    assert_eq!(lit_42_type["kind"], "intLiteral");
    assert_eq!(lit_42_type["value"], 42);
    assert_eq!(lit_42_type["display"], "Literal[42]");

    // Find the int annotation
    let int_type = types
        .values()
        .find(|t| t["kind"] == "instance" && t["display"] == "int")
        .expect("should have an 'int' instance type");
    assert_eq!(int_type["className"], "int");
}

#[test]
fn test_cross_file_resolution() {
    let dir = create_test_project(&[
        ("a.py", "x: int = 42\n"),
        ("b.py", "from a import x\ny = x + 1\n"),
    ]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("a.py", 2),
        &get_types_request("b.py", 3),
        &shutdown_request(99),
    ]);

    assert_eq!(responses.len(), 4);

    // b.py should have x typed as int
    let b_result = &responses[2]["result"];
    let b_nodes: Vec<NodeInfo> = serde_json::from_value(b_result["nodes"].clone()).unwrap();

    // The import alias should resolve to 'int'
    let alias_node = b_nodes
        .iter()
        .find(|n| n.node_kind == "Alias")
        .expect("b.py should have an Alias node");
    assert!(
        alias_node.type_id.is_some(),
        "import alias should have a type"
    );
}

#[test]
fn test_cross_request_dedup() {
    let dir = create_test_project(&[
        ("a.py", "x: int = 42\n"),
        ("b.py", "from a import x\ny = x + 1\n"),
    ]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("a.py", 2),
        &get_types_request("b.py", 3),
        &shutdown_request(99),
    ]);

    let a_types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();
    let b_types: TypeMap = serde_json::from_value(responses[2]["result"]["types"].clone()).unwrap();

    // a.py should introduce 'int' as a new type
    let a_has_int = a_types.values().any(|t| t["display"] == "int");
    assert!(a_has_int, "a.py should introduce 'int' type");

    // b.py should NOT re-introduce 'int' (already seen from a.py)
    let b_has_int = b_types.values().any(|t| t["display"] == "int");
    assert!(
        !b_has_int,
        "b.py should NOT re-introduce 'int' — it was already sent with a.py"
    );

    // b.py nodes should still reference the 'int' type ID from a.py
    let b_nodes: Vec<NodeInfo> =
        serde_json::from_value(responses[2]["result"]["nodes"].clone()).unwrap();
    let int_type_id = a_types
        .iter()
        .find(|(_, t)| t["display"] == "int")
        .map(|(id, _)| id.parse::<u32>().unwrap())
        .unwrap();

    let b_uses_int = b_nodes.iter().any(|n| n.type_id == Some(int_type_id));
    assert!(
        b_uses_int,
        "b.py nodes should reference the same 'int' type ID as a.py"
    );
}

#[test]
fn test_function_and_class_types() {
    let dir = create_test_project(&[(
        "c.py",
        r#"def greet(name: str) -> str:
    return f"Hello, {name}!"

class Animal:
    species: str = "unknown"
"#,
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("c.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Should have a function type for greet
    let has_function = types
        .values()
        .any(|t| t["kind"] == "function" && t["display"].as_str().unwrap_or("").contains("greet"));
    assert!(has_function, "should have a function type for 'greet'");

    // Should have a class literal for Animal
    let has_class = types.values().any(|t| {
        t["kind"] == "classLiteral" && t["display"].as_str().unwrap_or("").contains("Animal")
    });
    assert!(has_class, "should have a class literal for 'Animal'");

    // Should have str instance type
    let has_str = types
        .values()
        .any(|t| t["kind"] == "instance" && t["display"] == "str");
    assert!(has_str, "should have 'str' instance type");
}

#[test]
fn test_union_type() {
    let dir = create_test_project(&[("u.py", "x: int | str = 42\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("u.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Should have a union type int | str
    let union_type = types
        .values()
        .find(|t| t["kind"] == "union" && t["display"].as_str() == Some("int | str"));
    assert!(
        union_type.is_some(),
        "should have an 'int | str' union type"
    );

    let union = union_type.unwrap();
    let members = union["members"].as_array().unwrap();
    assert_eq!(members.len(), 2, "int | str union should have 2 members");
}

#[test]
fn test_type_form() {
    // PEP 747 `TypeForm[T]` value — exercises the `typeForm` descriptor and its
    // `typeArgument` cross-reference into the registry.
    let dir = create_test_project(&[(
        "tf.py",
        "from typing_extensions import TypeForm\n\
         string_form: TypeForm[str] = str\n\
         reveal_type(string_form)\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("tf.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Should have a `TypeForm[str]` type-form descriptor.
    let type_form = types
        .values()
        .find(|t| t["kind"] == "typeForm" && t["display"].as_str() == Some("TypeForm[str]"))
        .expect("should have a 'TypeForm[str]' typeForm type");

    // Its `typeArgument` should reference the `str` type in the registry.
    let arg_id = type_form["typeArgument"]
        .as_u64()
        .expect("typeForm should have a typeArgument id");
    let arg = &types[&arg_id.to_string()];
    assert_eq!(
        arg["display"], "str",
        "typeArgument should resolve to 'str'"
    );
}

#[test]
fn test_typed_dict_extra_items() {
    // PEP 728 `extra_items=` — exercises the `typedDict` descriptor's `extraItems`
    // field and its `typeId` cross-reference into the registry.
    let dir = create_test_project(&[(
        "td.py",
        "from typing_extensions import TypedDict\n\
         class Movie(TypedDict, extra_items=int):\n\
         \x20   name: str\n\
         m: Movie = {\"name\": \"Blade Runner\"}\n\
         reveal_type(m)\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("td.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let movie = types
        .values()
        .find(|t| t["kind"] == "typedDict" && t["name"] == "Movie")
        .expect("should have a 'Movie' typedDict type");

    // Not closed, and exposes extra items of type `int` that are mutable.
    assert_ne!(
        movie["closed"],
        serde_json::json!(true),
        "Movie is not closed"
    );
    let extra = &movie["extraItems"];
    assert_eq!(extra["readOnly"], false, "extra_items=int is mutable");
    let type_id = extra["typeId"]
        .as_u64()
        .expect("extraItems should carry a typeId");
    assert_eq!(
        types[&type_id.to_string()]["display"],
        "int",
        "extraItems typeId should resolve to 'int'"
    );
}

#[test]
fn test_typed_dict_closed() {
    // PEP 728 `closed=True` — the `typedDict` descriptor should report `closed: true`
    // and carry no `extraItems`.
    let dir = create_test_project(&[(
        "tdc.py",
        "from typing_extensions import TypedDict\n\
         class Sealed(TypedDict, closed=True):\n\
         \x20   name: str\n\
         s: Sealed = {\"name\": \"x\"}\n\
         reveal_type(s)\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("tdc.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let sealed = types
        .values()
        .find(|t| t["kind"] == "typedDict" && t["name"] == "Sealed")
        .expect("should have a 'Sealed' typedDict type");

    assert_eq!(sealed["closed"], true, "Sealed is closed");
    assert!(
        sealed["extraItems"].is_null(),
        "closed TypedDict has no extraItems"
    );
}

#[test]
fn test_type_registry() {
    let dir = create_test_project(&[("a.py", "x: int = 42\n"), ("b.py", "y: str = 'hello'\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("a.py", 2),
        &get_types_request("b.py", 3),
        &get_type_registry_request(4),
        &shutdown_request(99),
    ]);

    let registry: TypeMap =
        serde_json::from_value(responses[3]["result"]["types"].clone()).unwrap();

    // Registry should contain types from both files
    let has_int = registry.values().any(|t| t["display"] == "int");
    let has_str = registry.values().any(|t| t["display"] == "str");
    let has_lit_42 = registry.values().any(|t| t["display"] == "Literal[42]");

    assert!(has_int, "registry should have 'int'");
    assert!(has_str, "registry should have 'str'");
    assert!(has_lit_42, "registry should have 'Literal[42]'");
}

#[test]
fn test_generic_function_type_parameters() {
    let dir = create_test_project(&[("g.py", "def identity[T](x: T) -> T: return x\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("g.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the function type for 'identity'
    let func_type = types
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "identity")
        .expect("should have a function type for 'identity'");

    // Should have typeParameters with one entry
    let type_params = func_type["typeParameters"]
        .as_array()
        .expect("typeParameters should be an array");
    assert_eq!(
        type_params.len(),
        1,
        "identity[T] should have 1 type parameter"
    );

    // The type parameter should point to a TypeVar named T
    let tv_id = type_params[0].to_string();
    let tv_type = &types[&tv_id];
    assert_eq!(tv_type["kind"], "typeVar");
    assert_eq!(tv_type["name"], "T");
}

#[test]
fn test_generic_class_type_parameters() {
    let dir = create_test_project(&[("gc.py", "class Box[T]:\n    value: T\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("gc.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the class literal for 'Box'
    let class_type = types
        .values()
        .find(|t| t["kind"] == "classLiteral" && t["className"] == "Box")
        .expect("should have a classLiteral for 'Box'");

    // Should have typeParameters with one entry
    let type_params = class_type["typeParameters"]
        .as_array()
        .expect("typeParameters should be an array");
    assert_eq!(type_params.len(), 1, "Box[T] should have 1 type parameter");

    // The type parameter should point to a TypeVar named T
    let tv_id = type_params[0].to_string();
    let tv_type = &types[&tv_id];
    assert_eq!(tv_type["kind"], "typeVar");
    assert_eq!(tv_type["name"], "T");
}

#[test]
fn test_non_generic_function_no_type_parameters() {
    let dir = create_test_project(&[("ng.py", "def add(a: int, b: int) -> int: return a + b\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("ng.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the function type for 'add'
    let func_type = types
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "add")
        .expect("should have a function type for 'add'");

    // typeParameters should be absent (skip_serializing_if = "Vec::is_empty")
    assert!(
        func_type.get("typeParameters").is_none(),
        "non-generic function should not have typeParameters key"
    );
}

#[test]
fn test_generic_call_type_arguments() {
    let dir = create_test_project(&[(
        "g.py",
        "def identity[T](x: T) -> T: return x\nresult = identity(42)\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("g.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let nodes: Vec<NodeInfo> = serde_json::from_value(result["nodes"].clone()).unwrap();
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the ExprCall node for identity(42)
    let call_node = nodes
        .iter()
        .find(|n| n.node_kind == "ExprCall")
        .expect("should have an ExprCall node");

    let call_sig = call_node
        .call_signature
        .as_ref()
        .expect("ExprCall should have a call signature");

    // Should have one type argument (T resolved to int)
    assert_eq!(
        call_sig.type_arguments.len(),
        1,
        "identity(42) should have 1 type argument, got {:?}",
        call_sig.type_arguments
    );

    // The type argument should be Literal[42] or int
    let ta_id = call_sig.type_arguments[0].to_string();
    let ta_type = &types[&ta_id];
    assert!(
        ta_type["kind"] == "intLiteral" || ta_type["kind"] == "instance",
        "type argument should be int-like, got {:?}",
        ta_type
    );
}

#[test]
fn test_error_before_initialize() {
    let responses = run_session(&[&get_types_request("a.py", 1), &shutdown_request(99)]);

    assert_eq!(responses.len(), 2);
    assert!(
        responses[0]["error"].is_object(),
        "should return error before initialize"
    );
}

#[test]
fn test_invalid_file() {
    let dir = create_test_project(&[]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("nonexistent.py", 2),
        &shutdown_request(99),
    ]);

    assert_eq!(responses.len(), 3);
    assert!(
        responses[1]["error"].is_object(),
        "should return error for nonexistent file"
    );
}

#[test]
fn test_parameter_default_type() {
    let dir = create_test_project(&[("d.py", "def f(x: int = 42): pass\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("d.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the function type for 'f'
    let func_type = types
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "f")
        .expect("should have a function type for 'f'");

    let params = func_type["parameters"].as_array().unwrap();
    let x_param = params
        .iter()
        .find(|p| p["name"] == "x")
        .expect("should have parameter 'x'");

    assert_eq!(x_param["hasDefault"], true);
    let default_id = x_param["defaultTypeId"]
        .as_u64()
        .expect("x should have a defaultTypeId");

    // The default type should be Literal[42]
    let default_type = &types[&default_id.to_string()];
    assert_eq!(default_type["kind"], "intLiteral");
    assert_eq!(default_type["value"], 42);
}

#[test]
fn test_specialized_return_type() {
    let dir = create_test_project(&[(
        "g.py",
        "def identity[T](x: T) -> T: return x\nresult = identity(42)\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("g.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let nodes: Vec<NodeInfo> = serde_json::from_value(result["nodes"].clone()).unwrap();
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the ExprCall node for identity(42)
    let call_node = nodes
        .iter()
        .find(|n| n.node_kind == "ExprCall")
        .expect("should have an ExprCall node");

    let call_sig = call_node
        .call_signature
        .as_ref()
        .expect("ExprCall should have a call signature");

    // The return type should be specialized to Literal[42], not the generic T
    let ret_id = call_sig
        .return_type_id
        .expect("call signature should have a return type");
    let ret_type = &types[&ret_id.to_string()];
    assert_eq!(
        ret_type["kind"], "intLiteral",
        "specialized return type should be intLiteral, got {:?}",
        ret_type
    );
    assert_eq!(ret_type["value"], 42);
}

#[test]
fn call_signature_is_the_overload_the_call_matches() {
    let dir = create_test_project(&[(
        "o.py",
        "from typing import overload\n\
         @overload\n\
         def conv(x: int) -> str: ...\n\
         @overload\n\
         def conv(x: str) -> int: ...\n\
         def conv(x): return x\n\
         conv(\"1\")\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("o.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let nodes: Vec<NodeInfo> = serde_json::from_value(result["nodes"].clone()).unwrap();
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    let class_name = |id: u32| types[&id.to_string()]["className"].clone();

    let call_sig = nodes
        .iter()
        .find(|n| n.node_kind == "ExprCall")
        .and_then(|n| n.call_signature.as_ref())
        .expect("conv(\"1\") should have a call signature");

    assert_eq!(class_name(call_sig.parameters[0].type_id.unwrap()), "str");
    assert_eq!(class_name(call_sig.return_type_id.unwrap()), "int");
}

#[test]
fn test_instance_supertypes() {
    let dir = create_test_project(&[(
        "inh.py",
        "class Animal: pass\nclass Dog(Animal): pass\nd = Dog()\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("inh.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the Instance type for Dog (the type of `d`)
    let dog_instance = types
        .values()
        .find(|t| t["kind"] == "instance" && t["className"] == "Dog")
        .expect("should have an Instance for Dog");

    let supertypes = dog_instance["supertypes"]
        .as_array()
        .expect("Dog instance should have supertypes");
    assert!(
        !supertypes.is_empty(),
        "Dog instance should have at least one supertype"
    );

    // One of the supertypes should resolve to type[Animal]
    let has_animal_supertype = supertypes.iter().any(|st_id| {
        let st = &types[&st_id.to_string()];
        st["className"] == "Animal"
    });
    assert!(
        has_animal_supertype,
        "Dog's supertypes should include Animal, got: {:?}",
        supertypes
            .iter()
            .map(|id| &types[&id.to_string()])
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_module_names() {
    let dir = create_test_project(&[
        (
            "mymodule.py",
            "class MyClass: pass\ndef my_func() -> int: return 1\n",
        ),
        (
            "main.py",
            "from mymodule import MyClass, my_func\nx = MyClass()\ny = my_func()\n",
        ),
    ]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("mymodule.py", 2),
        &get_types_request("main.py", 3),
        &get_type_registry_request(4),
        &shutdown_request(99),
    ]);

    let registry: TypeMap =
        serde_json::from_value(responses[3]["result"]["types"].clone()).unwrap();

    // ClassLiteral for MyClass should have module_name "mymodule"
    let class_type = registry
        .values()
        .find(|t| t["kind"] == "classLiteral" && t["className"] == "MyClass")
        .expect("should have classLiteral for MyClass");
    assert_eq!(
        class_type["moduleName"],
        "mymodule",
        "MyClass classLiteral should have moduleName 'mymodule', got {:?}",
        class_type.get("moduleName")
    );

    // Function for my_func should have module_name "mymodule"
    let func_type = registry
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "my_func")
        .expect("should have function for my_func");
    assert_eq!(
        func_type["moduleName"],
        "mymodule",
        "my_func should have moduleName 'mymodule', got {:?}",
        func_type.get("moduleName")
    );

    // Instance of MyClass should have module_name "mymodule"
    let instance_type = registry
        .values()
        .find(|t| t["kind"] == "instance" && t["className"] == "MyClass")
        .expect("should have instance for MyClass");
    assert_eq!(
        instance_type["moduleName"],
        "mymodule",
        "MyClass instance should have moduleName 'mymodule', got {:?}",
        instance_type.get("moduleName")
    );
}

#[test]
fn a_file_reached_through_symlinks_is_named_from_the_root_it_is_importable_under() {
    // The package lives under `store/libs/pkg`, and both roots are reached through
    // symlinks: `exec/libs` links to `store/libs`, and the project root is `link`.
    let dir = create_test_project(&[
        ("store/libs/pkg/pkg/__init__.py", ""),
        ("store/libs/pkg/pkg/core.py", "class Base: ...\n"),
        ("store/libs/pkg/pkg/sub/__init__.py", ""),
        (
            "store/libs/pkg/pkg/sub/impl.py",
            "from pkg.core import Base\n\n\nclass Impl(Base): ...\n",
        ),
        (
            "exec/ty.toml",
            "[environment]\nextra-paths = [\"libs/pkg\"]\n",
        ),
        ("exec/main.py", "class Thing: ...\n"),
    ]);
    std::os::unix::fs::symlink(dir.path().join("store/libs"), dir.path().join("exec/libs"))
        .unwrap();
    std::os::unix::fs::symlink(dir.path().join("exec"), dir.path().join("link")).unwrap();
    let root = dir.path().join("link");

    let responses = run_session(&[
        &initialize_request(root.to_str().unwrap(), 1),
        &get_types_request(root.join("libs/pkg/pkg/sub/impl.py").to_str().unwrap(), 2),
        &get_types_request(root.join("main.py").to_str().unwrap(), 3),
        &shutdown_request(99),
    ]);

    // `Base` arrives through an import, so it is named through the search roots however
    // the file was spelled; the classes declared in the two files have to agree with it.
    assert_eq!(qualified_name(&responses[1], "Base"), "pkg.core.Base");
    assert_eq!(qualified_name(&responses[1], "Impl"), "pkg.sub.impl.Impl");
    assert_eq!(qualified_name(&responses[2], "Thing"), "main.Thing");
}

#[test]
fn a_file_symlinked_into_the_project_is_named_from_the_project_root() {
    // `proj/vendor` links to a directory outside the project, which no search root
    // covers: the file is importable only as the path it was asked for names it.
    let dir = create_test_project(&[
        ("external/vendor/__init__.py", ""),
        ("external/vendor/mod.py", "class Vendored: ...\n"),
        ("proj/main.py", "from vendor.mod import Vendored\n"),
    ]);
    std::os::unix::fs::symlink(
        dir.path().join("external/vendor"),
        dir.path().join("proj/vendor"),
    )
    .unwrap();
    let root = dir.path().join("proj");

    let responses = run_session(&[
        &initialize_request(root.to_str().unwrap(), 1),
        &get_types_request(root.join("vendor/mod.py").to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    assert_eq!(
        qualified_name(&responses[1], "Vendored"),
        "vendor.mod.Vendored"
    );
}

/// The `qualifiedName` of the one `classLiteral` named `class_name` in a response.
fn qualified_name(response: &serde_json::Value, class_name: &str) -> serde_json::Value {
    let types: TypeMap = serde_json::from_value(response["result"]["types"].clone()).unwrap();
    types
        .values()
        .find(|t| t["kind"] == "classLiteral" && t["className"] == class_name)
        .unwrap_or_else(|| panic!("should have classLiteral for '{class_name}'"))["qualifiedName"]
        .clone()
}

#[test]
fn test_typevar_variance_covariant() {
    let dir = create_test_project(&[(
        "v.py",
        "from typing import TypeVar\nT_co = TypeVar('T_co', covariant=True)\nclass Box[T_co]: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("v.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find a TypeVar — any T_co should have a variance field
    let tv = types
        .values()
        .find(|t| t["kind"] == "typeVar" && t["name"] == "T_co");
    if let Some(tv) = tv {
        assert!(
            tv.get("variance").is_some(),
            "typeVar should have a variance field, got {:?}",
            tv
        );
    }
}

#[test]
fn test_typevar_variance_on_pep695() {
    let dir = create_test_project(&[("vp.py", "def identity[T](x: T) -> T: return x\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("vp.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let tv = types
        .values()
        .find(|t| t["kind"] == "typeVar" && t["name"] == "T")
        .expect("should have a TypeVar T");

    // PEP 695 typevars should have an inferred variance
    assert!(
        tv.get("variance").is_some(),
        "PEP 695 typeVar should have variance, got {:?}",
        tv
    );
    let variance = tv["variance"].as_str().unwrap();
    assert!(
        ["covariant", "contravariant", "invariant"].contains(&variance),
        "variance should be a valid value, got {:?}",
        variance
    );
}

#[test]
fn test_typevar_with_upper_bound() {
    let dir = create_test_project(&[(
        "b.py",
        "from typing import TypeVar\nT = TypeVar('T', bound=int)\ndef f(x: T) -> T: return x\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("b.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the TypeVar T used as a type parameter of function f
    let func_type = types
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "f")
        .expect("should have function f");
    let type_params = func_type["typeParameters"]
        .as_array()
        .expect("should have typeParameters");
    assert_eq!(type_params.len(), 1);

    let tv_id = type_params[0].to_string();
    let tv = &types[&tv_id];
    assert_eq!(tv["kind"], "typeVar");
    assert_eq!(tv["name"], "T");

    // Should have an upperBound pointing to int
    assert!(
        tv.get("upperBound").is_some(),
        "bounded TypeVar should have upperBound, got {:?}",
        tv
    );
    let bound_id = tv["upperBound"].to_string();
    let bound_type = &types[&bound_id];
    assert_eq!(
        bound_type["className"], "int",
        "upper bound should be int, got {:?}",
        bound_type
    );
}

#[test]
fn test_typevar_with_constraints() {
    let dir = create_test_project(&[(
        "c.py",
        "from typing import TypeVar\nT = TypeVar('T', int, str)\ndef f(x: T) -> T: return x\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("c.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Find the TypeVar T used as a type parameter of function f
    let func_type = types
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "f")
        .expect("should have function f");
    let type_params = func_type["typeParameters"]
        .as_array()
        .expect("should have typeParameters");
    assert_eq!(type_params.len(), 1);

    let tv_id = type_params[0].to_string();
    let tv = &types[&tv_id];
    assert_eq!(tv["kind"], "typeVar");
    assert_eq!(tv["name"], "T");

    // Should have constraints with two entries (int and str)
    let constraints = tv["constraints"]
        .as_array()
        .expect("constrained TypeVar should have constraints array");
    assert_eq!(
        constraints.len(),
        2,
        "TypeVar(T, int, str) should have 2 constraints, got {:?}",
        constraints
    );

    // Verify the constraint types are int and str
    let constraint_names: Vec<&str> = constraints
        .iter()
        .filter_map(|c| {
            let cid = c.to_string();
            types[&cid]["className"].as_str()
        })
        .collect();
    assert!(
        constraint_names.contains(&"int") && constraint_names.contains(&"str"),
        "constraints should include int and str, got {:?}",
        constraint_names
    );
}

#[test]
fn test_typevar_no_bounds_no_constraints() {
    let dir = create_test_project(&[("nb.py", "def identity[T](x: T) -> T: return x\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("nb.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let tv = types
        .values()
        .find(|t| t["kind"] == "typeVar" && t["name"] == "T")
        .expect("should have TypeVar T");

    // Unbounded TypeVar should not have upperBound or constraints keys
    assert!(
        tv.get("upperBound").is_none(),
        "unbounded TypeVar should not have upperBound, got {:?}",
        tv
    );
    assert!(
        tv.get("constraints").is_none(),
        "unconstrained TypeVar should not have constraints key, got {:?}",
        tv
    );
}

#[test]
fn test_param_spec_signature() {
    // A callable typed `Callable[P, R]` — the signature's *args/**kwargs
    // stand in for the ParamSpec tail.
    let dir = create_test_project(&[(
        "ps.py",
        "from typing import Callable, ParamSpec, TypeVar\n\
         P = ParamSpec(\"P\")\n\
         R = TypeVar(\"R\")\n\
         def run(cb: Callable[P, R]) -> R: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("ps.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let run_fn = types
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "run")
        .expect("should have function 'run'");
    let cb_param = run_fn["parameters"]
        .as_array()
        .expect("parameters array")
        .iter()
        .find(|p| p["name"] == "cb")
        .expect("should have 'cb' parameter");
    let cb_type_id = cb_param["typeId"].as_u64().expect("cb typeId") as u32;
    let cb_type = types
        .get(&cb_type_id.to_string())
        .expect("cb type descriptor");
    assert_eq!(cb_type["kind"], "callable");

    let params = cb_type["parameters"]
        .as_array()
        .expect("callable parameters array");

    let ps_params: Vec<&serde_json::Value> = params
        .iter()
        .filter(|p| p.get("paramSpecName").is_some())
        .collect();
    assert_eq!(
        ps_params.len(),
        2,
        "expected 2 ParamSpec-backed params (*args, **kwargs), got {:?}",
        params
    );
    for p in &ps_params {
        assert_eq!(p["paramSpecName"], "P");
        assert!(
            p.get("concatenatePrefix").is_none(),
            "pure ParamSpec signature should not mark params as concatenatePrefix, got {:?}",
            p
        );
    }

    assert!(
        !params
            .iter()
            .any(|p| p.get("concatenatePrefix") == Some(&serde_json::Value::Bool(true))),
        "pure ParamSpec signature should not have any concatenatePrefix params, got {:?}",
        params
    );
}

#[test]
fn test_concatenate_signature() {
    // `Callable[Concatenate[int, P], R]` — leading positional params should be
    // marked as concatenatePrefix, and the synthesized *args/**kwargs should
    // carry the ParamSpec name.
    let dir = create_test_project(&[(
        "cc.py",
        "from typing import Callable, Concatenate, ParamSpec, TypeVar\n\
         P = ParamSpec(\"P\")\n\
         R = TypeVar(\"R\")\n\
         def run(cb: Callable[Concatenate[int, P], R]) -> R: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("cc.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let run_fn = types
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "run")
        .expect("should have function 'run'");
    let cb_param = run_fn["parameters"]
        .as_array()
        .expect("parameters array")
        .iter()
        .find(|p| p["name"] == "cb")
        .expect("should have 'cb' parameter");
    let cb_type_id = cb_param["typeId"].as_u64().expect("cb typeId") as u32;
    let cb_type = types
        .get(&cb_type_id.to_string())
        .expect("cb type descriptor");
    assert_eq!(cb_type["kind"], "callable");

    let params = cb_type["parameters"]
        .as_array()
        .expect("callable parameters array");

    let prefix_params: Vec<&serde_json::Value> = params
        .iter()
        .filter(|p| p.get("concatenatePrefix") == Some(&serde_json::Value::Bool(true)))
        .collect();
    assert_eq!(
        prefix_params.len(),
        1,
        "expected 1 concatenate prefix param, got {:?}",
        params
    );

    let ps_params: Vec<&serde_json::Value> = params
        .iter()
        .filter(|p| p.get("paramSpecName") == Some(&serde_json::json!("P")))
        .collect();
    assert_eq!(
        ps_params.len(),
        2,
        "expected 2 ParamSpec-backed params (*args, **kwargs), got {:?}",
        params
    );
    for p in &ps_params {
        assert!(
            p.get("concatenatePrefix").is_none(),
            "variadic ParamSpec params should not be marked as concatenatePrefix, got {:?}",
            p
        );
    }
}

#[test]
fn test_non_paramspec_signature_has_no_flags() {
    // A plain signature should not emit concatenatePrefix or paramSpecName on any parameter.
    let dir =
        create_test_project(&[("plain.py", "def add(a: int, b: int) -> int: return a + b\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("plain.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let add_fn = types
        .values()
        .find(|t| t["kind"] == "function" && t["name"] == "add")
        .expect("should have function 'add'");
    for p in add_fn["parameters"].as_array().unwrap() {
        assert!(
            p.get("concatenatePrefix").is_none(),
            "plain signature param should not have concatenatePrefix: {:?}",
            p
        );
        assert!(
            p.get("paramSpecName").is_none(),
            "plain signature param should not have paramSpecName: {:?}",
            p
        );
    }
}

#[test]
fn test_library_lists_modules_and_symbols() {
    let dir = create_test_project(&[
        ("mypkg/__init__.py", "VERSION: str = \"1.0\"\n"),
        ("mypkg/core.py", "class Widget:\n    size: int = 1\n"),
    ]);
    let pkg_root = dir.path().join("mypkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let modules = result["modules"].as_array().expect("modules array");

    let core = modules
        .iter()
        .find(|m| m["name"] == "mypkg.core")
        .expect("should list mypkg.core");

    let widget = core["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "Widget")
        .expect("mypkg.core should expose Widget");
    let widget_type_id = widget["typeId"].as_u64().unwrap();

    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    assert_eq!(types[&widget_type_id.to_string()]["kind"], "classLiteral");
}

#[test]
fn test_library_excludes_private_modules() {
    let dir = create_test_project(&[
        ("mypkg/__init__.py", ""),
        ("mypkg/public.py", "class Public: pass\n"),
        ("mypkg/_private.py", "class Hidden: pass\n"),
        ("mypkg/_internal/__init__.py", ""),
        ("mypkg/_internal/secret.py", "class Secret: pass\n"),
    ]);
    let pkg_root = dir.path().join("mypkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let modules = responses[1]["result"]["modules"].as_array().unwrap();
    let names: Vec<&str> = modules
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();

    assert!(
        names.contains(&"mypkg.public"),
        "public module kept: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.contains("_private")),
        "drop _private.py: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.contains("_internal")),
        "drop _internal pkg: {names:?}"
    );
}

#[test]
fn test_library_prefers_pyi_stub() {
    let dir = create_test_project(&[
        ("mypkg/__init__.py", ""),
        ("mypkg/mod.py", "value = 1\n"),
        ("mypkg/mod.pyi", "value: str\n"),
    ]);
    let pkg_root = dir.path().join("mypkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let modules = result["modules"].as_array().unwrap();
    let m = modules
        .iter()
        .find(|m| m["name"] == "mypkg.mod")
        .expect("mypkg.mod present");
    assert_eq!(m["file"], "mypkg/mod.pyi", "should choose the stub file");

    let value = m["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "value")
        .expect("value symbol");
    let type_id = value["typeId"].as_u64().unwrap();
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    assert_eq!(types[&type_id.to_string()]["display"], "str");
}

#[test]
fn test_library_symbol_visibility() {
    let dir = create_test_project(&[
        ("mypkg/__init__.py", ""),
        (
            "mypkg/curated.py",
            "__all__ = [\"Exported\"]\nclass Exported: pass\nclass Hidden: pass\n",
        ),
        ("mypkg/plain.py", "class Shown: pass\ndef _helper(): pass\n"),
    ]);
    let pkg_root = dir.path().join("mypkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let modules = responses[1]["result"]["modules"].as_array().unwrap();

    let curated = modules
        .iter()
        .find(|m| m["name"] == "mypkg.curated")
        .unwrap();
    let curated_syms: Vec<&str> = curated["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(
        curated_syms.contains(&"Exported"),
        "Exported kept: {curated_syms:?}"
    );
    assert!(
        !curated_syms.contains(&"Hidden"),
        "Hidden excluded by __all__: {curated_syms:?}"
    );

    let plain = modules.iter().find(|m| m["name"] == "mypkg.plain").unwrap();
    let plain_syms: Vec<&str> = plain["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(plain_syms.contains(&"Shown"), "Shown kept: {plain_syms:?}");
    assert!(
        !plain_syms.contains(&"_helper"),
        "_helper excluded: {plain_syms:?}"
    );
}

#[test]
fn test_library_boundary_classref() {
    let dir = create_test_project(&[
        ("mypkg/__init__.py", ""),
        (
            "mypkg/core.py",
            "class Widget:\n    size: int = 1\n\ndef make() -> Widget:\n    return Widget()\n",
        ),
    ]);
    let pkg_root = dir.path().join("mypkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // The in-package class is a full classLiteral with members.
    let widget = types
        .values()
        .find(|t| t["kind"] == "classLiteral" && t["className"] == "Widget")
        .expect("Widget should be a full classLiteral");
    assert!(
        widget["members"]
            .as_array()
            .map(|m| !m.is_empty())
            .unwrap_or(false),
        "Widget should carry members"
    );

    // `int` (typeshed, outside the package) must appear ONLY as a classRef.
    let int_full = types
        .values()
        .any(|t| t["kind"] == "classLiteral" && t["className"] == "int");
    assert!(!int_full, "int must not be expanded as a full classLiteral");
    let int_ref = types
        .values()
        .any(|t| t["kind"] == "classRef" && t["className"] == "int");
    assert!(int_ref, "int should appear as a classRef");
}

/// Module-level statements that both declare and bind a name, plus one that
/// only binds.
fn declared_and_bound_project() -> tempfile::TempDir {
    create_test_project(&[
        ("mypkg/__init__.py", ""),
        (
            "mypkg/m.py",
            "import sys\n\nannotated: int = 1\nplain = 2\n\ndef func(a: int) -> str:\n    return str(a)\n\nclass Klass:\n    pass\n",
        ),
    ])
}

fn module_symbols(dir: &tempfile::TempDir) -> (Vec<String>, TypeMap) {
    let pkg_root = dir.path().join("mypkg");
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);
    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    let module = result["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "mypkg.m")
        .expect("mypkg.m")
        .clone();
    let names = module["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_string())
        .collect();
    (names, types)
}

#[test]
fn test_library_module_symbol_names_are_unique() {
    let dir = declared_and_bound_project();
    let (names, _) = module_symbols(&dir);

    let mut distinct = names.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        names, distinct,
        "each name should be emitted once: {names:?}"
    );
}

#[test]
fn test_library_symbol_carries_declared_type() {
    let dir = declared_and_bound_project();
    let pkg_root = dir.path().join("mypkg");
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);
    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    let module = result["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "mypkg.m")
        .expect("mypkg.m");
    let annotated = module["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "annotated")
        .expect("annotated symbol");
    let id = annotated["typeId"].as_u64().unwrap().to_string();
    // The declaration governs: `int`, not the bound `Literal[1]`.
    assert_eq!(types[&id]["kind"], "instance");
    assert_eq!(types[&id]["className"], "int");
}

#[test]
fn test_library_cross_module_in_package_is_classliteral() {
    // A class defined in a sibling module and imported must remain a full
    // classLiteral (defined inside the package), NOT collapse to a classRef.
    let dir = create_test_project(&[
        ("mypkg/__init__.py", ""),
        ("mypkg/a.py", "class A:\n    x: int = 0\n"),
        (
            "mypkg/b.py",
            "from mypkg.a import A\n\ndef make() -> A:\n    return A()\n",
        ),
    ]);
    let pkg_root = dir.path().join("mypkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // A must be a full classLiteral with members, and must NOT appear as a classRef.
    let a_full = types
        .values()
        .find(|t| t["kind"] == "classLiteral" && t["className"] == "A");
    assert!(
        a_full.is_some(),
        "sibling-module class A should be a full classLiteral, got types: {:#?}",
        types
            .values()
            .filter(|t| t["className"] == "A")
            .collect::<Vec<_>>()
    );
    assert!(
        a_full.unwrap()["members"]
            .as_array()
            .map(|m| !m.is_empty())
            .unwrap_or(false),
        "A should carry members"
    );
    let a_ref = types
        .values()
        .any(|t| t["kind"] == "classRef" && t["className"] == "A");
    assert!(!a_ref, "in-package class A must not be a classRef");
}

#[test]
fn test_library_all_keeps_underscore_reexport() {
    let dir = create_test_project(&[
        ("mypkg/__init__.py", ""),
        (
            "mypkg/m.py",
            "__all__ = [\"_Reexported\"]\nclass _Reexported: pass\nclass NotExported: pass\n",
        ),
    ]);
    let pkg_root = dir.path().join("mypkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(pkg_root.to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let modules = responses[1]["result"]["modules"].as_array().unwrap();
    let m = modules.iter().find(|m| m["name"] == "mypkg.m").unwrap();
    let syms: Vec<&str> = m["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(
        syms.contains(&"_Reexported"),
        "underscore name in __all__ kept: {syms:?}"
    );
    assert!(
        !syms.contains(&"NotExported"),
        "non-underscore name absent from __all__ dropped: {syms:?}"
    );
}

/// Fixture shaped like a distribution that installs two top-level packages
/// (mypy/mypyc): `otherpkg` references a class whose body lives in `mypkg`.
fn cross_root_project() -> tempfile::TempDir {
    create_test_project(&[
        ("mypkg/__init__.py", ""),
        ("mypkg/models.py", "class Shared:\n    x: int = 0\n"),
        ("otherpkg/__init__.py", ""),
        (
            "otherpkg/use.py",
            "from mypkg.models import Shared\n\ndef make() -> Shared:\n    return Shared()\n",
        ),
    ])
}

#[test]
fn test_library_multi_root_spans_boundary() {
    let dir = cross_root_project();
    let mypkg = dir.path().join("mypkg");
    let otherpkg = dir.path().join("otherpkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_roots_request(
            &[mypkg.to_str().unwrap(), otherpkg.to_str().unwrap()],
            &[],
            2,
        ),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let modules = result["modules"].as_array().expect("modules array");
    let names: Vec<&str> = modules
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"mypkg.models") && names.contains(&"otherpkg.use"),
        "both roots contribute modules: {names:?}"
    );

    let use_mod = modules
        .iter()
        .find(|m| m["name"] == "otherpkg.use")
        .unwrap();
    assert_eq!(use_mod["file"], "otherpkg/use.py");
    let models_mod = modules
        .iter()
        .find(|m| m["name"] == "mypkg.models")
        .unwrap();
    assert_eq!(models_mod["file"], "mypkg/models.py");

    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    let shared = types
        .values()
        .find(|t| t["kind"] == "classLiteral" && t["className"] == "Shared")
        .expect("Shared should be a full classLiteral across the root union");
    assert!(
        shared["members"]
            .as_array()
            .map(|m| !m.is_empty())
            .unwrap_or(false),
        "Shared should carry members"
    );
    assert!(
        !types
            .values()
            .any(|t| t["kind"] == "classRef" && t["className"] == "Shared"),
        "Shared must not be a classRef when its root is in the set"
    );
}

#[test]
fn test_library_single_root_collapses_cross_root_class() {
    // Negative control for test_library_multi_root_spans_boundary.
    let dir = cross_root_project();
    let otherpkg = dir.path().join("otherpkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_roots_request(&[otherpkg.to_str().unwrap()], &[], 2),
        &shutdown_request(99),
    ]);

    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();
    assert!(
        types
            .values()
            .any(|t| t["kind"] == "classRef" && t["className"] == "Shared"),
        "Shared should be a classRef when mypkg is outside the root set"
    );
    assert!(
        !types
            .values()
            .any(|t| t["kind"] == "classLiteral" && t["className"] == "Shared"),
        "Shared must not be expanded when mypkg is outside the root set"
    );
}

/// Nested variant of [`cross_root_project`]: `otherpkg` aliases `Outer.Inner`,
/// whose FQN cannot be rebuilt from `moduleName` + `className` alone.
fn nested_cross_root_project() -> tempfile::TempDir {
    create_test_project(&[
        ("mypkg/__init__.py", ""),
        (
            "mypkg/models.py",
            "class Outer:\n    class Inner:\n        x: int = 0\n",
        ),
        ("otherpkg/__init__.py", ""),
        (
            "otherpkg/use.py",
            "from mypkg.models import Outer\n\nAlias = Outer.Inner\n",
        ),
    ])
}

#[test]
fn test_library_class_ref_qualified_name_joins_across_boundary() {
    let dir = nested_cross_root_project();
    let mypkg = dir.path().join("mypkg");
    let otherpkg = dir.path().join("otherpkg");

    let collapsed = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_roots_request(&[otherpkg.to_str().unwrap()], &[], 2),
        &shutdown_request(99),
    ]);
    let types: TypeMap = serde_json::from_value(collapsed[1]["result"]["types"].clone()).unwrap();
    let class_ref = types
        .values()
        .find(|t| t["kind"] == "classRef" && t["className"] == "Inner")
        .expect("Inner should be a classRef when mypkg is outside the root set");
    assert_eq!(class_ref["qualifiedName"], "mypkg.models.Outer.Inner");

    let expanded = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_roots_request(
            &[mypkg.to_str().unwrap(), otherpkg.to_str().unwrap()],
            &[],
            2,
        ),
        &shutdown_request(99),
    ]);
    let types: TypeMap = serde_json::from_value(expanded[1]["result"]["types"].clone()).unwrap();
    let class_literal = types
        .values()
        .find(|t| t["kind"] == "classLiteral" && t["className"] == "Inner")
        .expect("Inner should be a classLiteral across the root union");
    assert_eq!(class_literal["qualifiedName"], "mypkg.models.Outer.Inner");
}

#[test]
fn test_library_class_ref_omits_unidentifiable_qualified_name() {
    let dir = create_test_project(&[
        ("mypkg/__init__.py", ""),
        (
            "mypkg/anon.py",
            "import sys\n\nC = type(sys.argv[0], (), {\"a\": 1})\nD = type(sys.argv[1], (), {\"b\": \"s\"})\n",
        ),
        ("otherpkg/__init__.py", ""),
        ("otherpkg/use.py", "from mypkg.anon import C, D\n"),
    ]);
    let otherpkg = dir.path().join("otherpkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_roots_request(&[otherpkg.to_str().unwrap()], &[], 2),
        &shutdown_request(99),
    ]);

    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();
    let refs: Vec<_> = types
        .values()
        .filter(|t| t["kind"] == "classRef" && t["className"] == "<unknown>")
        .collect();

    assert_eq!(refs.len(), 2, "both runtime-named classes should be refs");
    for r in refs {
        assert!(
            r["qualifiedName"].is_null(),
            "both refs would carry `mypkg.anon.<unknown>`, joining as one class, got {r}"
        );
    }
}

#[test]
fn test_library_file_root() {
    // pytest installs a bare `py.py` alongside its packages; single-module
    // distributions are the same shape.
    let dir = create_test_project(&[
        ("py.py", "class Bare:\n    value: int = 0\n"),
        ("_six.py", "class Compat:\n    n: int = 0\n"),
    ]);
    let py = dir.path().join("py.py");
    let six = dir.path().join("_six.py");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_roots_request(&[py.to_str().unwrap(), six.to_str().unwrap()], &[], 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let modules = result["modules"].as_array().expect("modules array");

    let py_mod = modules
        .iter()
        .find(|m| m["name"] == "py")
        .expect("file root should yield one module");
    assert_eq!(py_mod["file"], "py.py");
    let bare = py_mod["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "Bare")
        .expect("py should expose Bare");

    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    let bare_id = bare["typeId"].as_u64().unwrap().to_string();
    assert_eq!(types[&bare_id]["kind"], "classLiteral");

    assert!(
        modules.iter().any(|m| m["name"] == "_six"),
        "an explicitly named file root is kept regardless of its name"
    );
}

/// The `typeId` of `symbol` in `module` of a `getLibraryApi` result, as a type-map key.
fn library_symbol_id(result: &serde_json::Value, module: &str, symbol: &str) -> String {
    let modules = result["modules"].as_array().expect("modules array");
    let module = modules
        .iter()
        .find(|m| m["name"] == module)
        .unwrap_or_else(|| panic!("should list module '{module}': {modules:?}"));
    module["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == symbol)
        .unwrap_or_else(|| panic!("should list symbol '{symbol}'"))["typeId"]
        .as_u64()
        .unwrap()
        .to_string()
}

#[test]
fn library_root_symlinked_into_the_project_keeps_its_classes_local() {
    // `proj/vendor` links to a directory outside every search root, so its files
    // are importable only under the symlinked spelling of the root.
    let dir = create_test_project(&[
        ("external/vendor/__init__.py", ""),
        ("external/vendor/mod.py", "class Vendored: ...\n"),
        ("proj/main.py", ""),
    ]);
    std::os::unix::fs::symlink(
        dir.path().join("external/vendor"),
        dir.path().join("proj/vendor"),
    )
    .unwrap();
    let root = dir.path().join("proj");

    let responses = run_session(&[
        &initialize_request(root.to_str().unwrap(), 1),
        &get_library_api_request(root.join("vendor").to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    let id = library_symbol_id(result, "vendor.mod", "Vendored");
    assert_eq!(types[&id]["kind"], "classLiteral");
}

#[test]
fn library_discovers_a_module_file_symlinked_into_its_root() {
    let dir = create_test_project(&[
        ("store/impl.py", "class Linked: ...\n"),
        ("proj/mypkg/__init__.py", ""),
    ]);
    std::os::unix::fs::symlink(
        dir.path().join("store/impl.py"),
        dir.path().join("proj/mypkg/linked.py"),
    )
    .unwrap();
    let root = dir.path().join("proj");

    let responses = run_session(&[
        &initialize_request(root.to_str().unwrap(), 1),
        &get_library_api_request(root.join("mypkg").to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    library_symbol_id(&responses[1]["result"], "mypkg.linked", "Linked");
}

#[test]
fn library_stub_without_dunder_all_lists_only_reexported_imports() {
    let dir = create_test_project(&[
        ("mypkg/__init__.py", ""),
        (
            "mypkg/mod.pyi",
            "from typing import Any\nfrom os import path as path\nx: Any\n",
        ),
    ]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_request(dir.path().join("mypkg").to_str().unwrap(), 2),
        &shutdown_request(99),
    ]);

    let modules = responses[1]["result"]["modules"].as_array().unwrap();
    let names: Vec<&str> = modules
        .iter()
        .find(|m| m["name"] == "mypkg.mod")
        .expect("mypkg.mod present")["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["path", "x"]);
}

/// Fixture with one module excluded by the private-module filter and one symbol
/// excluded by the `__all__` filter despite its public name.
fn filtered_project() -> tempfile::TempDir {
    create_test_project(&[
        ("mypkg/__init__.py", ""),
        (
            "mypkg/public.py",
            "__all__ = [\"Exported\"]\nclass Exported: pass\nclass NotExported: pass\n",
        ),
        ("mypkg/_private.py", "class Hidden: pass\n"),
    ])
}

/// Module names, and the symbols of `mypkg.public`, from a `getLibraryApi` run
/// over `filtered_project()` with `flags` enabled.
fn filtered_run(flags: &[&str]) -> (Vec<String>, Vec<String>) {
    let dir = filtered_project();
    let pkg_root = dir.path().join("mypkg");

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_library_api_roots_request(&[pkg_root.to_str().unwrap()], flags, 2),
        &shutdown_request(99),
    ]);

    let modules = responses[1]["result"]["modules"]
        .as_array()
        .expect("modules array")
        .clone();
    let names = modules
        .iter()
        .map(|m| m["name"].as_str().unwrap().to_string())
        .collect();
    let symbols = modules
        .iter()
        .find(|m| m["name"] == "mypkg.public")
        .expect("mypkg.public present")["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_string())
        .collect();
    (names, symbols)
}

#[test]
fn test_library_visibility_filters_are_on_by_default() {
    let (names, symbols) = filtered_run(&[]);
    assert!(
        !names.iter().any(|n| n == "mypkg._private"),
        "private module dropped: {names:?}"
    );
    assert!(
        !symbols.iter().any(|s| s == "NotExported"),
        "name absent from __all__ dropped: {symbols:?}"
    );
    assert!(
        symbols.iter().any(|s| s == "Exported"),
        "exported name kept: {symbols:?}"
    );
}

#[test]
fn test_library_include_private_modules() {
    let (names, symbols) = filtered_run(&["includePrivateModules"]);
    assert!(
        names.iter().any(|n| n == "mypkg._private"),
        "private module kept: {names:?}"
    );
    assert!(
        !symbols.iter().any(|s| s == "NotExported"),
        "the symbol filter is unaffected: {symbols:?}"
    );
}

#[test]
fn test_library_include_non_exported_symbols() {
    let (names, symbols) = filtered_run(&["includeNonExportedSymbols"]);
    assert!(
        symbols.iter().any(|s| s == "NotExported"),
        "non-exported symbol kept: {symbols:?}"
    );
    assert!(
        !names.iter().any(|n| n == "mypkg._private"),
        "the module filter is unaffected: {names:?}"
    );
}

#[test]
fn test_library_include_everything() {
    let (names, symbols) = filtered_run(&["includePrivateModules", "includeNonExportedSymbols"]);
    assert!(
        names.iter().any(|n| n == "mypkg._private"),
        "private module kept: {names:?}"
    );
    assert!(
        symbols.iter().any(|s| s == "NotExported"),
        "non-exported symbol kept: {symbols:?}"
    );
}

fn get_stdlib_api_request(modules: &[&str], id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "getStdlibApi",
        "params": {"modules": modules},
        "id": id
    })
    .to_string()
}

#[test]
fn test_stdlib_single_module_with_classref_boundary() {
    // Extract just `string`: its own classes are full classLiterals, while a
    // referenced builtins class (str) — outside the requested set — is a classRef.
    let dir = create_test_project(&[("placeholder.py", "x = 1\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_stdlib_api_request(&["string"], 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let modules = result["modules"].as_array().expect("modules array");

    assert!(
        modules.iter().any(|m| m["name"] == "string"),
        "should emit `string`"
    );
    assert!(
        !modules.iter().any(|m| m["name"] == "os"),
        "should not emit unrequested `os`"
    );

    let string_mod = modules.iter().find(|m| m["name"] == "string").unwrap();
    let has_template = string_mod["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "Template");
    assert!(has_template, "string should expose Template");

    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    assert!(
        !types
            .values()
            .any(|t| t["kind"] == "classLiteral" && t["className"] == "str"),
        "builtins str must not be a full classLiteral"
    );
    assert!(
        types
            .values()
            .any(|t| t["kind"] == "classRef" && t["className"] == "str"),
        "builtins str should be a classRef"
    );
}

#[test]
fn stdlib_module_file_is_its_path_under_the_stdlib_directory() {
    let dir = create_test_project(&[]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_stdlib_api_request(&["os"], 2),
        &shutdown_request(99),
    ]);

    let modules = responses[1]["result"]["modules"].as_array().unwrap();
    let file = |name: &str| modules.iter().find(|m| m["name"] == name).unwrap()["file"].clone();
    assert_eq!(file("os"), "os/__init__.pyi");
    assert_eq!(file("os.path"), "os/path.pyi");
}

#[test]
fn test_stdlib_multi_module_local_set() {
    // Request `string` + `builtins` together: both are local, so builtins `str`
    // is a full classLiteral (not a classRef), and an unrequested module is absent.
    let dir = create_test_project(&[("placeholder.py", "x = 1\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_stdlib_api_request(&["string", "builtins"], 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let modules = result["modules"].as_array().expect("modules array");
    assert!(
        modules.iter().any(|m| m["name"] == "string"),
        "string emitted"
    );
    assert!(
        modules.iter().any(|m| m["name"] == "builtins"),
        "builtins emitted"
    );
    assert!(
        !modules.iter().any(|m| m["name"] == "os"),
        "os not requested"
    );

    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    // builtins is in the local set, so str is a full classLiteral, not a classRef.
    assert!(
        types
            .values()
            .any(|t| t["kind"] == "classLiteral" && t["className"] == "str"),
        "str should be a full classLiteral when builtins is in the local set"
    );
    assert!(
        !types
            .values()
            .any(|t| t["kind"] == "classRef" && t["className"] == "str"),
        "str should not be a classRef when builtins is requested"
    );
}

#[test]
fn stdlib_rejects_a_dotted_module_name() {
    let dir = create_test_project(&[]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_stdlib_api_request(&["os.path"], 2),
        &shutdown_request(99),
    ]);
    assert_eq!(responses[1]["error"]["code"], -32602);
}

#[test]
fn test_stdlib_all_modules_dump() {
    let dir = create_test_project(&[("placeholder.py", "x = 1\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        // No `modules` ⇒ all stdlib local, fully expanded.
        &get_stdlib_api_request(&[], 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let modules = result["modules"].as_array().expect("modules array");
    for expected in ["os", "sys", "collections", "builtins"] {
        assert!(
            modules.iter().any(|m| m["name"] == expected),
            "stdlib dump should include `{expected}`"
        );
    }
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();
    assert!(
        types
            .values()
            .any(|t| t["kind"] == "classLiteral" && t["className"] == "str"),
        "in a whole-stdlib dump, str should be a full classLiteral"
    );
    assert!(
        !types
            .values()
            .any(|t| t["kind"] == "classRef" && t["className"] == "str"),
        "in a whole-stdlib dump, str should not be a classRef"
    );
}

fn initialize_request_with_first_party_root(
    project_root: &str,
    first_party_root: &str,
    id: u64,
) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "initialize",
        "params": {"projectRoot": project_root, "firstPartyRoot": first_party_root},
        "id": id
    })
    .to_string()
}

#[test]
fn test_gettypes_first_party_boundary_classref() {
    // With a first-party boundary set at initialize, getTypes expands first-party
    // classes fully but emits external (stdlib/typeshed) classes as classRef.
    let dir = create_test_project(&[("a.py", "class Local:\n    val: int = 0\n")]);
    let root = dir.path().to_str().unwrap();

    let responses = run_session(&[
        &initialize_request_with_first_party_root(root, root, 1),
        &get_types_request("a.py", 2),
        &shutdown_request(99),
    ]);

    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();

    // Local is first-party (under the boundary root) → full classLiteral.
    assert!(
        types
            .values()
            .any(|t| t["kind"] == "classLiteral" && t["className"] == "Local"),
        "Local should be a full classLiteral"
    );
    // builtins `int` (typeshed, outside the boundary) → classRef, never a full classLiteral.
    assert!(
        !types
            .values()
            .any(|t| t["kind"] == "classLiteral" && t["className"] == "int"),
        "int must not be a full classLiteral under the first-party boundary"
    );
    assert!(
        types
            .values()
            .any(|t| t["kind"] == "classRef" && t["className"] == "int"),
        "int should be a classRef under the first-party boundary"
    );
}

#[test]
fn first_party_root_relative_to_the_project_root() {
    // The server's working directory is not the project.
    let dir = create_test_project(&[("pkg/__init__.py", ""), ("pkg/a.py", "class Local: ...\n")]);

    let responses = run_session(&[
        &initialize_request_with_first_party_root(dir.path().to_str().unwrap(), "pkg", 1),
        &get_types_request("pkg/a.py", 2),
        &shutdown_request(99),
    ]);

    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();
    assert!(
        types
            .values()
            .any(|t| t["kind"] == "classLiteral" && t["className"] == "Local"),
        "Local lies under the first-party root: {types:?}"
    );
}

#[test]
fn test_gettypes_no_boundary_full_expansion() {
    // Without a boundary (no firstPartyRoot), getTypes fully expands every class,
    // exactly as before — no classRef descriptors are produced.
    let dir = create_test_project(&[("a.py", "class Local:\n    val: int = 0\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("a.py", 2),
        &shutdown_request(99),
    ]);

    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();

    assert!(
        types
            .values()
            .any(|t| t["kind"] == "classLiteral" && t["className"] == "int"),
        "without a boundary, int should be a full classLiteral"
    );
    assert!(
        !types.values().any(|t| t["kind"] == "classRef"),
        "without a boundary, there should be no classRef descriptors"
    );
}

#[test]
fn test_typevar_tuple_kind() {
    // Both the legacy `TypeVarTuple("Ts")` and PEP 695 `[*Us]` spellings
    // collapse to the same typevarKind.
    let dir = create_test_project(&[(
        "vt.py",
        "from typing import TypeVarTuple, Unpack\n\
         Ts = TypeVarTuple(\"Ts\")\n\
         def legacy(*args: Unpack[Ts]) -> tuple[Unpack[Ts]]: ...\n\
         def pep695[*Us](*args: *Us) -> tuple[*Us]: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("vt.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    for name in ["Ts", "Us"] {
        let tv = types
            .values()
            .find(|t| t["kind"] == "typeVar" && t["name"] == name)
            .unwrap_or_else(|| panic!("should have typevar '{name}'"));
        assert_eq!(
            tv["typevarKind"], "TypeVarTuple",
            "typevar '{name}' should be a TypeVarTuple, got {tv:?}"
        );
    }
}

#[test]
fn test_subclass_of_protocol() {
    // `type[SomeProtocol]` reports the protocol's own class as its base,
    // and never the subclassOf descriptor itself.
    let dir = create_test_project(&[(
        "sp.py",
        "from typing import Protocol\n\
         class Proto(Protocol):\n\
         \x20   def meth(self) -> int: ...\n\
         def takes(c: type[Proto]) -> None: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("sp.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let (id, subclass_of) = types
        .iter()
        .find(|(_, t)| t["kind"] == "subclassOf" && t["display"] == "type[Proto]")
        .expect("should have subclassOf 'type[Proto]'");
    let base_id = subclass_of["base"].as_u64().expect("base") as u32;
    assert_ne!(
        &base_id.to_string(),
        id,
        "subclassOf base must not point at itself"
    );

    let base = types.get(&base_id.to_string()).expect("base descriptor");
    assert_eq!(base["kind"], "classLiteral");
    assert_eq!(base["className"], "Proto");
}

#[test]
fn test_known_instance_kind_and_payloads() {
    // knownInstanceKind distinguishes singletons that share a class, and the
    // functools.partial / range variants carry their payloads.
    let dir = create_test_project(&[(
        "ki.py",
        "import functools\n\
         def base(a: int, b: str, c: float) -> bytes: ...\n\
         p = functools.partial(base, 1)\n\
         non_empty = range(1, 10)\n\
         empty = range(0)\n\
         class Fn:\n\
         \x20   def __call__(self, x: int) -> str: ...\n\
         class Holder:\n\
         \x20   wrapped = staticmethod(Fn())\n\
         from typing import NewType\n\
         UserId = NewType('UserId', int)\n\
         import dataclasses\n\
         @dataclasses.dataclass\n\
         class D:\n\
         \x20   x: int = dataclasses.field(default=0)\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("ki.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let partial = types
        .values()
        .find(|t| t["kind"] == "knownInstance" && t["knownInstanceKind"] == "FunctoolsPartial")
        .expect("should have a FunctoolsPartial knownInstance");
    assert_eq!(partial["className"], "partial");
    assert!(
        partial.get("wrappedType").is_some(),
        "partial should carry the wrapped callable: {partial:?}"
    );
    // `base` takes three parameters; binding `1` leaves `b` and `c`.
    let params = partial["parameters"].as_array().expect("parameters array");
    assert_eq!(
        params
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["b", "c"]
    );

    let emptiness: Vec<bool> = types
        .values()
        .filter(|t| t["kind"] == "knownInstance" && t["knownInstanceKind"] == "Range")
        .filter_map(|t| t["isNonEmpty"].as_bool())
        .collect();
    assert!(
        emptiness.contains(&true) && emptiness.contains(&false),
        "expected both a non-empty and an empty range, got {emptiness:?}"
    );

    // A method wrapper carries the object it wraps; the `staticmethod[...]` instance
    // type it falls back to cannot express it.
    let wrapper = types
        .values()
        .find(|t| t["kind"] == "knownInstance" && t["knownInstanceKind"] == "MethodWrapper")
        .expect("should have a MethodWrapper knownInstance");
    assert_eq!(wrapper["className"], "staticmethod");
    let wrapped_id = wrapper["wrappedType"]
        .as_u64()
        .unwrap_or_else(|| panic!("method wrapper should carry what it wraps: {wrapper:?}"));
    assert_eq!(types[&wrapped_id.to_string()]["className"], "Fn");

    // `moduleName` is the module defining the class, as on the class's own descriptor;
    // ty looks `NewType` up through `typing_extensions`, but it is defined in `typing`.
    let module_of = |kind: &str| {
        types
            .values()
            .find(|t| t["kind"] == "knownInstance" && t["knownInstanceKind"] == kind)
            .unwrap_or_else(|| panic!("should have a {kind} knownInstance"))["moduleName"]
            .clone()
    };
    assert_eq!(module_of("NewType"), "typing");
    assert_eq!(module_of("Field"), "dataclasses");
}

#[test]
fn test_type_alias_qualified_name() {
    // A type alias reports the dotted path of its enclosing modules and classes.
    let dir = create_test_project(&[(
        "ta.py",
        "type Top[T] = list[T]\n\
         class Outer:\n\
         \x20   type Nested = set[int]\n\
         def uses(a: Top[int], b: Outer.Nested) -> None: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("ta.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let find = |name: &str| {
        types
            .values()
            .find(|t| t["kind"] == "typeAlias" && t["name"] == name)
            .unwrap_or_else(|| panic!("should have type alias '{name}'"))
            .clone()
    };

    assert_eq!(find("Top")["qualifiedName"], "ta.Top");
    assert_eq!(find("Nested")["qualifiedName"], "ta.Outer.Nested");
}

#[test]
fn test_implicit_recursive_alias() {
    let dir = create_test_project(&[(
        "ra.py",
        "R = tuple[int, \"R | None\"]\n\
         def f(x: R) -> None: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("ra.py", 2),
        &shutdown_request(99),
    ]);

    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();
    let alias = types
        .values()
        .find(|t| t["kind"] == "typeAlias" && t["name"] == "R")
        .unwrap_or_else(|| panic!("should have type alias 'R': {types:?}"));
    let value_id = alias["valueType"]
        .as_u64()
        .unwrap_or_else(|| panic!("alias should carry its unfolded body: {alias:?}"));
    assert_eq!(types[&value_id.to_string()]["className"], "tuple");
}

#[test]
fn test_nested_class_qualified_name() {
    // `moduleName` plus `className` would call `nc.Outer.Inner` just `nc.Inner`.
    let dir = create_test_project(&[(
        "nc.py",
        "class Outer:\n\
         \x20   class Inner: ...\n\
         class Top: ...\n\
         def f(a: Outer.Inner, b: Top) -> type[Outer.Inner]: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("nc.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let find = |kind: &str, name: &str| {
        types
            .values()
            .find(|t| t["kind"] == kind && t["className"] == name)
            .unwrap_or_else(|| panic!("should have {kind} '{name}'"))
            .clone()
    };

    assert_eq!(find("instance", "Inner")["qualifiedName"], "nc.Outer.Inner");
    assert_eq!(
        find("classLiteral", "Inner")["qualifiedName"],
        "nc.Outer.Inner"
    );
    // A top-level class keeps the plain `module.Class` form.
    assert_eq!(find("instance", "Top")["qualifiedName"], "nc.Top");
    assert_eq!(find("classLiteral", "Top")["qualifiedName"], "nc.Top");
}

#[test]
fn test_enum_qualified_name() {
    // Each enum needs two or more members: ty collapses a single-member enum to
    // its instance type, which yields no `enumLiteral` at all.
    let dir = create_test_project(&[(
        "en.py",
        "import enum\n\
         class Color(enum.Enum):\n\
         \x20   RED = 1\n\
         \x20   GREEN = 2\n\
         class Outer:\n\
         \x20   class Shade(enum.Enum):\n\
         \x20       DARK = 1\n\
         \x20       LIGHT = 2\n\
         r = Color.RED\n\
         d = Outer.Shade.DARK\n\
         def narrow(x: Color) -> None:\n\
         \x20   if x is not Color.RED:\n\
         \x20       reveal_type(x)\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("en.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let find = |kind: &str, name: &str| {
        types
            .values()
            .find(|t| t["kind"] == kind && t["className"] == name)
            .unwrap_or_else(|| panic!("should have {kind} '{name}'"))
            .clone()
    };

    assert_eq!(find("enumLiteral", "Color")["qualifiedName"], "en.Color");
    assert_eq!(
        find("enumLiteral", "Shade")["qualifiedName"],
        "en.Outer.Shade"
    );

    let complement = find("enumComplement", "Color");
    assert_eq!(complement["moduleName"], "en");
    assert_eq!(complement["qualifiedName"], "en.Color");
}

#[test]
fn test_typed_dict_qualified_name() {
    let dir = create_test_project(&[(
        "tdq.py",
        "from typing import TypedDict\n\
         class Movie(TypedDict):\n\
         \x20   name: str\n\
         class Outer:\n\
         \x20   class Book(TypedDict):\n\
         \x20       title: str\n\
         def f(a: Movie, b: Outer.Book) -> None: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("tdq.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let find = |name: &str| {
        types
            .values()
            .find(|t| t["kind"] == "typedDict" && t["name"] == name)
            .unwrap_or_else(|| panic!("should have typedDict '{name}'"))
            .clone()
    };

    assert_eq!(find("Movie")["qualifiedName"], "tdq.Movie");
    assert_eq!(find("Book")["qualifiedName"], "tdq.Outer.Book");
}

#[test]
fn test_same_named_typed_dicts_in_different_modules_stay_distinct() {
    let dir = create_test_project(&[
        (
            "a.py",
            "from typing import TypedDict\n\
             class Movie(TypedDict):\n\
             \x20   name: str\n",
        ),
        (
            "b.py",
            "from typing import TypedDict\n\
             class Movie(TypedDict):\n\
             \x20   title: str\n",
        ),
        (
            "uses.py",
            "import a\n\
             import b\n\
             def f(x: a.Movie, y: b.Movie) -> None: ...\n",
        ),
    ]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("uses.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let mut qualified: Vec<&str> = types
        .values()
        .filter(|t| t["kind"] == "typedDict" && t["name"] == "Movie")
        .map(|t| t["qualifiedName"].as_str().expect("qualifiedName"))
        .collect();
    qualified.sort_unstable();

    assert_eq!(qualified, vec!["a.Movie", "b.Movie"]);
}

#[test]
fn test_new_type_qualified_name() {
    let dir = create_test_project(&[(
        "nt.py",
        "from typing import NewType\n\
         UserId = NewType(\"UserId\", int)\n\
         class Outer:\n\
         \x20   Tag = NewType(\"Tag\", str)\n\
         u = UserId(1)\n\
         t = Outer.Tag(\"x\")\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("nt.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let find = |name: &str| {
        types
            .values()
            .find(|t| t["kind"] == "newType" && t["name"] == name)
            .unwrap_or_else(|| panic!("should have newType '{name}'"))
            .clone()
    };

    assert_eq!(find("UserId")["qualifiedName"], "nt.UserId");
    assert_eq!(find("Tag")["qualifiedName"], "nt.Outer.Tag");
}

#[test]
fn test_tuple_elements() {
    // Each tuple shape: fixed-length, homogeneous, unpacked TypeVarTuple, empty.
    let dir = create_test_project(&[(
        "tup.py",
        "from typing import TypeVarTuple\n\
         Ts = TypeVarTuple(\"Ts\")\n\
         def fixed() -> tuple[int, str]: ...\n\
         def homogeneous() -> tuple[int, ...]: ...\n\
         def mixed(*args: *Ts) -> tuple[int, *Ts, bool]: ...\n\
         def empty() -> tuple[()]: ...\n",
    )]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("tup.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    // Returns (kind, className) per element, resolving each element's type id.
    let elements_of = |display: &str| -> Vec<(String, String)> {
        let tuple = types
            .values()
            .find(|t| t["kind"] == "instance" && t["display"] == display)
            .unwrap_or_else(|| panic!("should have instance '{display}'"));
        tuple["tupleElements"]
            .as_array()
            .unwrap_or_else(|| panic!("'{display}' should have tupleElements: {tuple:?}"))
            .iter()
            .map(|e| {
                let id = e["typeId"].as_u64().expect("typeId") as u32;
                let referenced = types.get(&id.to_string()).expect("element descriptor");
                let name = referenced["className"]
                    .as_str()
                    .or_else(|| referenced["name"].as_str())
                    .unwrap_or_default();
                (
                    e["kind"].as_str().expect("kind").to_string(),
                    name.to_string(),
                )
            })
            .collect()
    };

    assert_eq!(
        elements_of("tuple[int, str]"),
        vec![
            ("fixed".to_string(), "int".to_string()),
            ("fixed".to_string(), "str".to_string()),
        ]
    );
    assert_eq!(
        elements_of("tuple[int, ...]"),
        vec![("homogeneous".to_string(), "int".to_string())]
    );
    assert_eq!(
        elements_of("tuple[int, *Ts@mixed, bool]"),
        vec![
            ("fixed".to_string(), "int".to_string()),
            ("typeVarTuple".to_string(), "Ts".to_string()),
            ("fixed".to_string(), "bool".to_string()),
        ]
    );

    // Empty list, not absent: absence is reserved for non-tuples.
    let empty = types
        .values()
        .find(|t| t["kind"] == "instance" && t["display"] == "tuple[()]")
        .expect("should have instance 'tuple[()]'");
    assert_eq!(empty["tupleElements"].as_array().map(Vec::len), Some(0));
}

#[test]
fn test_non_tuple_instance_has_no_tuple_elements() {
    let dir = create_test_project(&[("nt.py", "def f() -> list[int]: ...\n")]);

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("nt.py", 2),
        &shutdown_request(99),
    ]);

    let result = &responses[1]["result"];
    let types: TypeMap = serde_json::from_value(result["types"].clone()).unwrap();

    let list = types
        .values()
        .find(|t| t["kind"] == "instance" && t["display"] == "list[int]")
        .expect("should have instance 'list[int]'");
    assert!(
        list.get("tupleElements").is_none(),
        "non-tuple instance should omit tupleElements: {list:?}"
    );
}

/// Fixture: a package whose `__init__.py` re-exports constants defined in a
/// submodule, and a consumer reaching them by alias and by module attribute.
fn reexported_constants_project() -> tempfile::TempDir {
    create_test_project(&[
        ("pkg/_impl.py", "SEP: str = \"/\"\nLIMIT = 5\n"),
        ("pkg/__init__.py", "from pkg._impl import SEP, LIMIT\n"),
        (
            "main.py",
            "import pkg\nfrom pkg import SEP as SEPARATOR\n\nprint(SEPARATOR)\nprint(pkg.LIMIT)\n",
        ),
    ])
}

fn get_types_with_bindings_request(file: &str, id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "getTypes",
        "params": {"file": file, "includeBindings": true},
        "id": id
    })
    .to_string()
}

/// Returns the one node of `node_kind` spanning exactly `text`.
fn node_at<'a>(
    nodes: &'a [serde_json::Value],
    source: &str,
    node_kind: &str,
    text: &str,
) -> &'a serde_json::Value {
    let matches: Vec<&serde_json::Value> = nodes
        .iter()
        .filter(|n| {
            n["nodeKind"] == node_kind
                && &source
                    [n["start"].as_u64().unwrap() as usize..n["end"].as_u64().unwrap() as usize]
                    == text
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly one {node_kind} node spanning {text:?}, got {}",
        matches.len()
    );
    matches[0]
}

/// Returns the `binding` of the one node of `node_kind` spanning exactly `text`.
fn binding_at(
    nodes: &[serde_json::Value],
    source: &str,
    node_kind: &str,
    text: &str,
) -> serde_json::Value {
    node_at(nodes, source, node_kind, text)["binding"].clone()
}

#[test]
fn test_binding_follows_reexport_chain_for_name_and_attribute_references() {
    let dir = reexported_constants_project();
    let source = std::fs::read_to_string(dir.path().join("main.py")).unwrap();

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_with_bindings_request("main.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();

    // An annotated assignment: its value type reports `builtins`, and its name
    // needs the fallback in `definition_name_of`.
    assert_eq!(
        binding_at(&nodes, &source, "ExprName", "SEPARATOR"),
        serde_json::json!({"definedIn": "pkg._impl", "qualifiedName": "pkg._impl.SEP"}),
    );

    // Reached as a module attribute rather than an imported name.
    assert_eq!(
        binding_at(&nodes, &source, "ExprAttribute", "pkg.LIMIT"),
        serde_json::json!({"definedIn": "pkg._impl", "qualifiedName": "pkg._impl.LIMIT"}),
    );
}

#[test]
fn test_binding_qualified_name_carries_the_enclosing_class() {
    let dir = create_test_project(&[(
        "cls.py",
        "class Holder:\n    MAX = 10\n\n\nprint(Holder.MAX)\n",
    )]);
    let source = std::fs::read_to_string(dir.path().join("cls.py")).unwrap();

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_with_bindings_request("cls.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();

    assert_eq!(
        binding_at(&nodes, &source, "ExprAttribute", "Holder.MAX"),
        serde_json::json!({"definedIn": "cls", "qualifiedName": "cls.Holder.MAX"}),
    );
}

/// Fixture: `NAME` bound in both arms of a `sys.platform` conditional, with the
/// arms' bodies supplied by the caller. The platform is pinned so the `else` arm
/// is the live one on every host.
fn platform_conditional_project(win_body: &str, posix_body: &str) -> tempfile::TempDir {
    create_test_project(&[
        ("ty.toml", "[environment]\npython-platform = \"linux\"\n"),
        ("pkg/_win.py", win_body),
        ("pkg/_posix.py", posix_body),
        (
            "pkg/__init__.py",
            "import sys\n\nif sys.platform == \"win32\":\n    from pkg._win import NAME\nelse:\n    from pkg._posix import NAME\n",
        ),
        ("main.py", "from pkg import NAME\n\nprint(NAME)\n"),
    ])
}

fn assert_binds_to_posix_arm(dir: &tempfile::TempDir) {
    let source = std::fs::read_to_string(dir.path().join("main.py")).unwrap();
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_with_bindings_request("main.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();

    assert_eq!(
        binding_at(&nodes, &source, "ExprName", "NAME"),
        serde_json::json!({"definedIn": "pkg._posix", "qualifiedName": "pkg._posix.NAME"}),
    );
}

#[test]
fn test_binding_picks_the_branch_matching_the_inferred_type() {
    // `_win` is the first arm in source order; the inferred `Literal[30]` is what
    // makes `_posix` the right answer.
    assert_binds_to_posix_arm(&platform_conditional_project("NAME = 60\n", "NAME = 30\n"));
}

#[test]
fn test_binding_matches_a_declared_type_against_the_reference() {
    // The reference reads as the declared `int`, which no arm's *assigned* type
    // (`Literal[60]`, `Literal[30]`) equals.
    assert_binds_to_posix_arm(&platform_conditional_project(
        "NAME = 60\n",
        "NAME: int = 30\n",
    ));
}

#[test]
fn test_binding_survives_a_symbol_that_is_declared_before_it_is_bound() {
    let dir = create_test_project(&[
        ("cfg.py", "COUNT: int\nCOUNT = 3\n"),
        ("main.py", "from cfg import COUNT\n\nprint(COUNT)\n"),
    ]);
    let source = std::fs::read_to_string(dir.path().join("main.py")).unwrap();

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_with_bindings_request("main.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();

    // `COUNT: int` declares without binding, and asking ty for its binding type
    // aborts the process rather than returning.
    assert_eq!(
        binding_at(&nodes, &source, "ExprName", "COUNT"),
        serde_json::json!({"definedIn": "cfg", "qualifiedName": "cfg.COUNT"}),
    );
}

/// The `binding` of every `ExprName` spelled `name` in `m.py`, in source order.
fn name_bindings(files: &[(&str, &str)], name: &str) -> Vec<serde_json::Value> {
    let dir = create_test_project(files);
    let source = std::fs::read_to_string(dir.path().join("m.py")).unwrap();
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_with_bindings_request("m.py", 2),
        &shutdown_request(99),
    ]);
    responses[1]["result"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["nodeKind"] == "ExprName"
                && &source
                    [n["start"].as_u64().unwrap() as usize..n["end"].as_u64().unwrap() as usize]
                    == name
        })
        .map(|n| n["binding"].clone())
        .collect()
}

#[test]
fn a_rebound_name_binds_to_the_definition_that_reaches_it() {
    let bindings = name_bindings(
        &[
            ("a.py", "def f() -> int: ...\n"),
            (
                "m.py",
                "from a import f\n\nbefore = f\n\ndef f() -> str: ...\n\nafter = f\n",
            ),
        ],
        "f",
    );
    assert_eq!(
        bindings,
        [
            serde_json::json!({"definedIn": "a", "qualifiedName": "a.f"}),
            serde_json::json!({"definedIn": "m", "qualifiedName": "m.f"}),
        ],
    );
}

#[test]
fn a_builtin_binds_to_builtins() {
    assert_eq!(
        name_bindings(&[("m.py", "len\n")], "len"),
        [serde_json::json!({"definedIn": "builtins", "qualifiedName": "builtins.len"})],
    );
}

#[test]
fn a_name_declared_global_binds_to_the_module() {
    let bindings = name_bindings(
        &[(
            "m.py",
            "CACHE = None\n\ndef load():\n    global CACHE\n    CACHE = 1\n    return CACHE\n",
        )],
        "CACHE",
    );
    let cache = serde_json::json!({"definedIn": "m", "qualifiedName": "m.CACHE"});
    assert_eq!(bindings, [cache.clone(), cache.clone(), cache]);
}

#[test]
fn test_bindings_are_omitted_unless_requested() {
    let dir = reexported_constants_project();

    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("main.py", 2),
        &shutdown_request(99),
    ]);

    let nodes = responses[1]["result"]["nodes"].as_array().unwrap();
    assert!(
        nodes.iter().all(|n| n.get("binding").is_none()),
        "binding should be absent without includeBindings"
    );
    assert!(responses[1]["result"].get("symbols").is_none());
}

fn get_types_with_symbols_request(file: &str, id: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "getTypes",
        "params": {"file": file, "includeSymbols": true},
        "id": id
    })
    .to_string()
}

#[test]
fn responses_are_byte_identical_across_processes() {
    // Clients read a type or symbol table's entries in the order they arrive.
    let classes: String = (0..30)
        .map(|i| format!("class C{i}:\n    def m(self, x: int) -> 'C{i}': ...\n"))
        .collect();
    let dir = create_test_project(&[("mypkg/__init__.py", &classes)]);
    let pkg_root = dir.path().join("mypkg");
    let file = pkg_root.join("__init__.py");
    let run = || {
        run_session_lines(&[
            &initialize_request(dir.path().to_str().unwrap(), 1),
            &get_types_with_symbols_request(file.to_str().unwrap(), 2),
            &get_library_api_request(pkg_root.to_str().unwrap(), 3),
            &shutdown_request(99),
        ])
    };

    let first = run();
    assert_eq!(first.len(), 4);
    assert_eq!(first, run());
}

/// One `getTypes` result per file in `requested`, all from one session under
/// `includeSymbols`, each paired with the file's source.
fn symbol_results(files: &[(&str, &str)], requested: &[&str]) -> Vec<(String, serde_json::Value)> {
    let dir = create_test_project(files);
    let mut requests = vec![initialize_request(dir.path().to_str().unwrap(), 1)];
    for (i, file) in requested.iter().enumerate() {
        requests.push(get_types_with_symbols_request(file, i as u64 + 2));
    }
    requests.push(shutdown_request(99));
    let requests: Vec<&str> = requests.iter().map(String::as_str).collect();
    let responses = run_session(&requests);
    requested
        .iter()
        .enumerate()
        .map(|(i, file)| {
            let source = std::fs::read_to_string(dir.path().join(file)).unwrap();
            (source, responses[i + 1]["result"].clone())
        })
        .collect()
}

/// The `symbolId` bound at every node of `node_kind` spelled `text`, in source
/// order; `None` where the node has none.
fn symbol_ids(
    (source, result): &(String, serde_json::Value),
    node_kind: &str,
    text: &str,
) -> Vec<Option<u64>> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["nodeKind"] == node_kind
                && &source
                    [n["start"].as_u64().unwrap() as usize..n["end"].as_u64().unwrap() as usize]
                    == text
        })
        .map(|n| n["binding"]["symbolId"].as_u64())
        .collect()
}

/// Asserts every `ExprName` spelled `name` binds one symbol, and returns its id.
fn one_symbol(result: &(String, serde_json::Value), name: &str) -> u64 {
    let ids = symbol_ids(result, "ExprName", name);
    assert!(!ids.is_empty(), "no ExprName spelled {name:?}");
    let first = ids[0].unwrap_or_else(|| panic!("{name:?} has no symbolId"));
    assert_eq!(ids, vec![Some(first); ids.len()], "references to {name:?}");
    first
}

fn symbol_entry(result: &(String, serde_json::Value), id: u64) -> serde_json::Value {
    result.1["symbols"][id.to_string()].clone()
}

#[test]
fn a_parameter_declaration_and_its_uses_share_one_symbol() {
    let results = symbol_results(
        &[(
            "m.py",
            "def f(a, b=1):\n    return a + b\n\nlam = lambda c: c\n",
        )],
        &["m.py"],
    );
    let m = &results[0];

    let a = one_symbol(m, "a");
    let b = one_symbol(m, "b");
    let c = one_symbol(m, "c");
    assert_ne!(a, b);
    assert_eq!(symbol_ids(m, "Parameter", "a"), [Some(a)]);
    assert_eq!(symbol_ids(m, "Parameter", "b"), [Some(b)]);
    assert_eq!(symbol_ids(m, "ParameterWithDefault", "b=1"), [Some(b)]);
    assert_eq!(symbol_ids(m, "Parameter", "c"), [Some(c)]);
    assert_eq!(
        symbol_entry(m, a),
        serde_json::json!({
            "name": "a",
            "definedIn": "m",
            "qualifiedName": "m.<locals of function 'f'>.a"
        }),
    );
}

#[test]
fn every_kind_of_local_binding_gets_a_symbol() {
    let results = symbol_results(
        &[(
            "m.py",
            concat!(
                "def f(items, ctx, subject):\n",
                "    for item in items:\n",
                "        print(item)\n",
                "    with ctx as handle:\n",
                "        print(handle)\n",
                "    try:\n",
                "        pass\n",
                "    except ValueError as err:\n",
                "        print(err)\n",
                "    if (size := len(items)):\n",
                "        print(size)\n",
                "    print([elem for elem in items])\n",
                "    match subject:\n",
                "        case [captured]:\n",
                "            print(captured)\n",
            ),
        )],
        &["m.py"],
    );
    let m = &results[0];
    for name in ["item", "handle", "err", "size", "elem", "captured"] {
        let id = one_symbol(m, name);
        assert_eq!(symbol_entry(m, id)["name"], name);
    }
}

#[test]
fn same_named_locals_of_a_getter_and_setter_get_different_symbols() {
    let results = symbol_results(
        &[(
            "m.py",
            concat!(
                "class C:\n",
                "    @property\n",
                "    def value(self):\n",
                "        r = 1\n",
                "        return r\n",
                "\n",
                "    @value.setter\n",
                "    def value(self, v):\n",
                "        r = v\n",
                "        print(r)\n",
            ),
        )],
        &["m.py"],
    );
    let ids = symbol_ids(&results[0], "ExprName", "r");
    let (getter, setter) = (ids[0].unwrap(), ids[2].unwrap());
    assert_ne!(getter, setter);
    assert_eq!(
        ids,
        [Some(getter), Some(getter), Some(setter), Some(setter)]
    );
}

#[test]
fn a_closure_read_gets_the_enclosing_functions_symbol() {
    let results = symbol_results(
        &[(
            "m.py",
            "def outer():\n    v = 1\n    def inner():\n        return v\n    return inner\n",
        )],
        &["m.py"],
    );
    one_symbol(&results[0], "v");
}

#[test]
fn an_imported_name_gets_the_defining_modules_symbol_once_per_session() {
    let results = symbol_results(
        &[
            ("a.py", "X = 1\n"),
            ("m.py", "from a import X\n\nprint(X)\n"),
        ],
        &["m.py", "a.py"],
    );
    let (m, a) = (&results[0], &results[1]);

    let x = one_symbol(m, "X");
    assert_eq!(
        symbol_entry(m, x),
        serde_json::json!({"name": "X", "definedIn": "a", "qualifiedName": "a.X"}),
    );
    assert_eq!(one_symbol(a, "X"), x);
    assert!(
        a.1["symbols"].get(x.to_string()).is_none(),
        "a symbol already sent in this session is not sent again"
    );
}

#[test]
fn a_class_body_self_assignment_reads_the_module_and_binds_the_class() {
    let results = symbol_results(&[("m.py", "x = 0\n\nclass K:\n    x = x\n")], &["m.py"]);
    let m = &results[0];
    // Targets precede values in source order: the module `x`, then the class
    // body's target, then its value.
    let ids = symbol_ids(m, "ExprName", "x");
    let (module, class) = (ids[0].unwrap(), ids[1].unwrap());
    assert_ne!(module, class);
    assert_eq!(ids, [Some(module), Some(class), Some(module)]);
    assert_eq!(symbol_entry(m, class)["qualifiedName"], "m.K.x");
}

#[test]
fn a_global_or_nonlocal_name_gets_the_owning_scopes_symbol() {
    let results = symbol_results(
        &[(
            "m.py",
            concat!(
                "CACHE = None\n",
                "\n",
                "def load():\n",
                "    global CACHE\n",
                "    CACHE = 1\n",
                "    return CACHE\n",
                "\n",
                "def outer():\n",
                "    n = 0\n",
                "    def bump():\n",
                "        nonlocal n\n",
                "        n += 1\n",
                "        return n\n",
                "    return n\n",
            ),
        )],
        &["m.py"],
    );
    let m = &results[0];
    let cache = one_symbol(m, "CACHE");
    assert_eq!(symbol_entry(m, cache)["qualifiedName"], "m.CACHE");
    one_symbol(m, "n");
}

#[test]
fn a_walrus_in_a_comprehension_binds_the_containing_scopes_symbol() {
    let results = symbol_results(
        &[(
            "m.py",
            concat!(
                "def partial(values):\n",
                "    total = 0\n",
                "    sums = [total := total + v for v in values]\n",
                "    return total\n",
                "\n",
                "def first(rows):\n",
                "    if any([(last := w) for w in row] for row in rows):\n",
                "        return last\n",
                "\n",
                "hits = [(hit := v) for v in range(3)]\n",
                "print(hit)\n",
                "\n",
                "def outer(xs):\n",
                "    seen = 0\n",
                "    def inner():\n",
                "        nonlocal seen\n",
                "        [(seen := x) for x in xs]\n",
                "        return seen\n",
                "    return seen\n",
            ),
        )],
        &["m.py"],
    );
    let m = &results[0];
    for (name, expected) in [
        ("total", "m.<locals of function 'partial'>.total"),
        ("last", "m.<locals of function 'first'>.last"),
        ("hit", "m.hit"),
        ("seen", "m.<locals of function 'outer'>.seen"),
    ] {
        let id = one_symbol(m, name);
        assert_eq!(symbol_entry(m, id)["qualifiedName"], expected, "{name}");
    }
}

#[test]
fn a_file_outside_any_module_still_gets_symbols() {
    let results = symbol_results(&[("my-script.py", "x = 1\nprint(x)\n")], &["my-script.py"]);
    let script = &results[0];
    let x = one_symbol(script, "x");
    assert_eq!(symbol_entry(script, x), serde_json::json!({"name": "x"}));
}

#[test]
fn a_symbol_in_a_lambda_comprehension_or_type_params_scope_names_that_scope() {
    let results = symbol_results(
        &[(
            "m.py",
            concat!(
                "lam = lambda c: [x for x in c]\n",
                "s = {e for e in lam([])}\n",
                "d = {k: 1 for k in s}\n",
                "g = (y for y in d)\n",
                "def f[T](a: T) -> T:\n",
                "    return a\n",
                "class C[U]:\n",
                "    item: U\n",
                "type A[V] = list[V]\n",
            ),
        )],
        &["m.py"],
    );
    let m = &results[0];
    for (name, expected) in [
        ("c", "m.<locals of lambda>.c"),
        ("x", "m.<locals of lambda>.<locals of list comprehension>.x"),
        ("e", "m.<locals of set comprehension>.e"),
        ("k", "m.<locals of dict comprehension>.k"),
        ("y", "m.<locals of generator expression>.y"),
        ("T", "m.<type params of function 'f'>.T"),
        ("a", "m.<locals of function 'f'>.a"),
        ("U", "m.<type params of class 'C'>.U"),
        ("V", "m.<type params of type alias 'A'>.V"),
    ] {
        let id = one_symbol(m, name);
        assert_eq!(symbol_entry(m, id)["qualifiedName"], expected, "{name}");
    }
}

#[test]
fn an_import_ty_cannot_follow_names_no_defining_module() {
    let results = symbol_results(
        &[
            ("lib.py", "def present():\n    return 1\n"),
            (
                "m.py",
                concat!(
                    "from lib import gone\n",
                    "import nosuchmod\n",
                    "gone()\n",
                    "gone()\n",
                    "nosuchmod.f()\n",
                ),
            ),
        ],
        &["m.py"],
    );
    let m = &results[0];
    for name in ["gone", "nosuchmod"] {
        let id = one_symbol(m, name);
        assert_eq!(symbol_entry(m, id), serde_json::json!({"name": name}));
    }
}

#[test]
fn a_failed_import_and_another_binding_of_the_name_get_separate_symbols() {
    let results = symbol_results(
        &[
            ("lib.py", "def present():\n    return 1\n"),
            (
                "m.py",
                "from lib import gone\ngone()\ndef f(a=(gone := 1)):\n    pass\ngone\n",
            ),
        ],
        &["m.py"],
    );
    let m = &results[0];
    // The call reaches only the import. The walrus target and the last read are the
    // walrus's, which binds at module scope.
    let ids = symbol_ids(m, "ExprName", "gone");
    let (imported, bound) = (ids[0].unwrap(), ids[1].unwrap());
    assert_ne!(imported, bound);
    assert_eq!(ids, [Some(imported), Some(bound), Some(bound)]);
    assert_eq!(
        symbol_entry(m, imported),
        serde_json::json!({"name": "gone"})
    );
    assert_eq!(
        symbol_entry(m, bound),
        serde_json::json!({"name": "gone", "definedIn": "m", "qualifiedName": "m.gone"}),
    );
}

#[test]
fn one_shot_symbols_takes_precedence_over_bindings() {
    let dir = create_test_project(&[("m.py", "x = 1\nprint(x)\n")]);
    let root = dir.path().to_str().unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_ty-types"))
        .args([&format!("{root}/m.py"), "--bindings", "--symbols"])
        .output()
        .expect("failed to run ty-types");
    assert!(output.status.success());

    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let nodes = parsed["files"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    let ids: Vec<_> = nodes
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["nodeKind"] == "ExprName" && n["start"] == 0)
        .map(|n| n["binding"]["symbolId"].as_u64().expect("a symbol binding"))
        .collect();
    assert_eq!(ids.len(), 1);
    assert_eq!(
        parsed["symbols"][ids[0].to_string()]["qualifiedName"],
        "m.x"
    );
}

#[test]
fn one_file_failing_inference_does_not_end_the_session() {
    // A shadowing `typing.py` makes `dict(a=1)` panic ty's inference (astral-sh/ty#4454).
    let dir = create_test_project(&[
        ("typing.py", ""),
        ("trigger.py", "f = dict(a=1)\n"),
        ("good.py", "x: int = 1\n"),
    ]);
    let root = dir.path().to_str().unwrap();

    let responses = run_session(&[
        &initialize_request(root, 1),
        &get_types_request("trigger.py", 2),
        &get_types_request("good.py", 3),
        &shutdown_request(99),
    ]);

    let good = responses
        .iter()
        .find(|r| r["id"] == 3)
        .expect("the request after a failing one must still be answered");
    assert!(
        good["result"]["nodes"].is_array() || good["result"]["nodes"].is_object(),
        "expected types for good.py, got {good}"
    );

    // Conditional so the test still states something true once ty stops panicking here.
    let trigger = responses.iter().find(|r| r["id"] == 2).unwrap();
    if let Some(error) = trigger.get("error") {
        assert_eq!(error["code"], -32001, "inference failure code");
        assert!(
            error["message"].as_str().unwrap().contains("trigger.py"),
            "the error must name the file: {error}"
        );
    }
}

#[test]
fn one_shot_emits_the_files_it_could_analyze_and_reports_a_partial_run() {
    // Same trigger as above: see `one_file_failing_inference_does_not_end_the_session`.
    let dir = create_test_project(&[
        ("typing.py", ""),
        ("trigger.py", "f = dict(a=1)\n"),
        ("good.py", "x: int = 1\n"),
    ]);
    let root = dir.path().to_str().unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_ty-types"))
        .args([
            &format!("{root}/trigger.py"),
            &format!("{root}/good.py"),
            "--project-root",
            root,
        ])
        .output()
        .expect("failed to run ty-types");

    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout must be valid JSON even on failure");
    let files = parsed["files"].as_object().unwrap();
    assert!(
        files.keys().any(|k| k.ends_with("good.py")),
        "a file that failed must not suppress the ones that succeeded: {:?}",
        files.keys().collect::<Vec<_>>()
    );

    if !files.keys().any(|k| k.ends_with("trigger.py")) {
        assert!(
            !output.status.success(),
            "a skipped file must make the run report failure"
        );
    }
}

#[test]
fn a_narrowed_reference_still_reports_the_reachable_branch() {
    // `isinstance` narrows `NAME` to `int` at the second reference, which is also
    // what the dead `_win` branch declares.
    let dir = create_test_project(&[
        ("ty.toml", "[environment]\npython-platform = \"linux\"\n"),
        ("pkg/_win.py", "NAME: int = 60\n"),
        ("pkg/_posix.py", "NAME: int | str = 30\n"),
        (
            "pkg/__init__.py",
            "import sys\nif sys.platform == \"win32\":\n    from ._win import NAME\nelse:\n    from ._posix import NAME\n",
        ),
        (
            "main.py",
            "from pkg import NAME\nif isinstance(NAME, int):\n    print(NAME)\n",
        ),
    ]);
    let root = dir.path().to_str().unwrap();

    let responses = run_session(&[
        &initialize_request(root, 1),
        &serde_json::json!({
            "jsonrpc": "2.0", "method": "getTypes",
            "params": {"file": "main.py", "includeBindings": true}, "id": 2
        })
        .to_string(),
        &shutdown_request(99),
    ]);

    let nodes = responses
        .iter()
        .find(|r| r["id"] == 2)
        .expect("getTypes must answer")["result"]["nodes"]
        .as_array()
        .unwrap()
        .clone();

    let bindings: Vec<&str> = nodes
        .iter()
        .filter(|n| n["nodeKind"] == "ExprName")
        .filter_map(|n| n["binding"]["qualifiedName"].as_str())
        .filter(|q| q.ends_with(".NAME"))
        .collect();

    assert_eq!(
        bindings,
        vec!["pkg._posix.NAME", "pkg._posix.NAME"],
        "both references must name the branch live on this platform"
    );
}

#[test]
fn an_unidentifiable_class_reports_no_qualified_name() {
    // ty spells a class built from a runtime name `<unknown>`. Two of them in one
    // scope render identically, and clients key a class by this field.
    let dir = create_test_project(&[(
        "anon.py",
        "def g(n: str, m: str):\n    C = type(n, (), {\"a\": 1})\n    D = type(m, (), {\"b\": \"s\"})\n    return C(), D()\n",
    )]);
    let root = dir.path().to_str().unwrap();

    let responses = run_session(&[
        &initialize_request(root, 1),
        &get_types_request("anon.py", 2),
        &shutdown_request(99),
    ]);

    let types = responses.iter().find(|r| r["id"] == 2).unwrap()["result"]["types"]
        .as_object()
        .unwrap()
        .clone();

    let unknown: Vec<&str> = types
        .values()
        .filter_map(|t| t["qualifiedName"].as_str())
        .filter(|q| q.contains("<unknown>"))
        .collect();

    assert!(
        unknown.is_empty(),
        "a name that cannot identify a class must be omitted, got {unknown:?}"
    );
}

/// Fixture: `f` declared on `A` and on `C`, with `B` in between declaring nothing,
/// so the class that declares what `super().f` resolves to is neither the pivot
/// (`C`) nor the next class in the MRO (`B`).
fn skipped_mro_level_project() -> tempfile::TempDir {
    create_test_project(&[(
        "mro.py",
        "class A:\n\
         \x20   def f(self) -> int:\n\
         \x20       return 1\n\
         \n\
         class B(A):\n\
         \x20   pass\n\
         \n\
         class C(B):\n\
         \x20   def f(self) -> str:\n\
         \x20       return \"c\"\n\
         \n\
         \x20   def go(self):\n\
         \x20       self.f()\n\
         \x20       super().f()\n\
         \n\
         \x20   def helper(self):\n\
         \x20       def inner() -> None: ...\n\
         \x20       return inner\n\
         \n\
         def top() -> None: ...\n",
    )])
}

/// Returns the descriptor of the one node of `node_kind` spanning exactly `text`.
fn descriptor_at(
    nodes: &[serde_json::Value],
    types: &TypeMap,
    source: &str,
    node_kind: &str,
    text: &str,
) -> serde_json::Value {
    let type_id = node_at(nodes, source, node_kind, text)["typeId"]
        .as_u64()
        .expect("node should be typed");
    types[&type_id.to_string()].clone()
}

fn mro_fixture_response() -> (tempfile::TempDir, String, Vec<serde_json::Value>, TypeMap) {
    let dir = skipped_mro_level_project();
    let source = std::fs::read_to_string(dir.path().join("mro.py")).unwrap();
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("mro.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();
    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();
    (dir, source, nodes, types)
}

#[test]
fn test_a_method_names_the_class_that_declares_it() {
    let (_dir, source, nodes, types) = mro_fixture_response();

    let qualified_name_of = |descriptor: &serde_json::Value| {
        let class_id = descriptor["declaringClassId"]
            .as_u64()
            .unwrap_or_else(|| panic!("expected a declaringClassId, got {descriptor}"));
        types[&class_id.to_string()]["qualifiedName"].clone()
    };

    let over_super = descriptor_at(&nodes, &types, &source, "ExprAttribute", "super().f");
    assert_eq!(qualified_name_of(&over_super), "mro.A");

    let over_self = descriptor_at(&nodes, &types, &source, "ExprAttribute", "self.f");
    assert_eq!(qualified_name_of(&over_self), "mro.C");
}

#[test]
fn test_a_super_receiver_reports_its_pivot_class_and_receiver() {
    let (_dir, source, nodes, types) = mro_fixture_response();

    let receiver = descriptor_at(&nodes, &types, &source, "ExprCall", "super()");
    assert_eq!(receiver["kind"], "super");

    let pivot = &types[&receiver["pivotClassId"].as_u64().unwrap().to_string()];
    assert_eq!(pivot["qualifiedName"], "mro.C");

    // Implicitly `self` inside a method body.
    let bound_to = &types[&receiver["receiverId"].as_u64().unwrap().to_string()];
    assert_eq!(bound_to["kind"], "typeVar");
    assert_eq!(bound_to["name"], "Self");
}

#[test]
fn test_a_function_outside_a_class_body_names_no_declaring_class() {
    let (_dir, _source, _nodes, types) = mro_fixture_response();

    let function_named = |name: &str| {
        types
            .values()
            .find(|t| t["kind"] == "function" && t["name"] == name)
            .unwrap_or_else(|| panic!("expected a function descriptor for {name}"))
    };

    assert!(function_named("top")["declaringClassId"].is_null());
    // A method body encloses `inner`, but does not declare it.
    assert!(function_named("inner")["declaringClassId"].is_null());
}

/// The `(nodeKind, source text, typeId)` of every node lying within `range`, in the
/// order the walk emitted them.
fn nodes_within(
    nodes: &[serde_json::Value],
    source: &str,
    range: std::ops::Range<usize>,
) -> Vec<(String, String, Option<u64>)> {
    nodes
        .iter()
        .filter_map(|n| {
            let start = n["start"].as_u64().unwrap() as usize;
            let end = n["end"].as_u64().unwrap() as usize;
            (range.start <= start && end <= range.end).then(|| {
                (
                    n["nodeKind"].as_str().unwrap().to_string(),
                    source[start..end].to_string(),
                    n["typeId"].as_u64(),
                )
            })
        })
        .collect()
}

#[test]
fn test_a_quoted_annotation_body_yields_the_nodes_of_the_unquoted_form() {
    let source = concat!(
        "from typing import Dict, List\n",
        "quoted: \"Dict[str, List[int]]\" = {}\n",
        "plain: Dict[str, List[int]] = {}\n",
    );
    let dir = create_test_project(&[("q.py", source)]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("q.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();

    let annotation = "Dict[str, List[int]]";
    let quoted = source.find(annotation).unwrap();
    let plain = source.rfind(annotation).unwrap();
    let in_quotes = nodes_within(&nodes, source, quoted..quoted + annotation.len());

    let shape: Vec<(&str, &str)> = in_quotes
        .iter()
        .map(|(kind, text, _)| (kind.as_str(), text.as_str()))
        .collect();
    assert_eq!(
        shape,
        vec![
            ("ExprSubscript", "Dict[str, List[int]]"),
            ("ExprName", "Dict"),
            ("ExprTuple", "str, List[int]"),
            ("ExprName", "str"),
            ("ExprSubscript", "List[int]"),
            ("ExprName", "List"),
            ("ExprName", "int"),
        ],
        "the body's head, its arguments and its nested subscript each need a node"
    );
    assert_eq!(
        in_quotes,
        nodes_within(&nodes, source, plain..plain + annotation.len()),
        "quoting an annotation must not change the types its parts resolve to"
    );

    let string_node = node_at(
        &nodes,
        source,
        "ExprStringLiteral",
        &format!("\"{annotation}\""),
    );
    assert_eq!(
        string_node["typeId"].as_u64(),
        in_quotes[0].2,
        "the string keeps a node of its own, carrying the type its body resolves to"
    );
}

#[test]
fn test_a_string_that_is_not_a_forward_reference_stays_a_leaf() {
    let source = concat!(
        "from typing import Literal\n",
        "raw: r\"int\" = 0\n",
        "escaped: \"in\\x74\" = 0\n",
        "concatenated: \"in\" \"t\" = 0\n",
        "malformed: \"int[\" = 0\n",
        "value: Literal[\"int\"] = \"int\"\n",
    );
    let dir = create_test_project(&[("s.py", source)]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("s.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();

    let strings: Vec<&serde_json::Value> = nodes
        .iter()
        .filter(|n| n["nodeKind"] == "ExprStringLiteral")
        .collect();
    assert_eq!(strings.len(), 6, "fixture should hold six string literals");

    for string in strings {
        let start = string["start"].as_u64().unwrap() as usize;
        let end = string["end"].as_u64().unwrap() as usize;
        let inside: Vec<&str> = nodes
            .iter()
            .filter_map(|n| {
                let node =
                    n["start"].as_u64().unwrap() as usize..n["end"].as_u64().unwrap() as usize;
                (start <= node.start && node.end <= end && (node.start, node.end) != (start, end))
                    .then(|| &source[node])
            })
            .collect();
        assert!(
            inside.is_empty(),
            "{} is not a forward reference, so nothing should be emitted inside it: {inside:?}",
            &source[start..end]
        );
    }
}

#[test]
fn test_a_quote_nested_in_a_quoted_annotation_descends_too() {
    let source = concat!(
        "class Later: pass\n",
        "nested: \"dict[str, 'Later']\" = {}\n",
        "plain: Later = Later()\n",
    );
    let dir = create_test_project(&[("n.py", source)]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("n.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();

    let inner = source.find("'Later'").unwrap() + 1;
    let in_inner_quotes = nodes_within(&nodes, source, inner..inner + "Later".len());

    let shape: Vec<(&str, &str)> = in_inner_quotes
        .iter()
        .map(|(kind, text, _)| (kind.as_str(), text.as_str()))
        .collect();
    assert_eq!(
        shape,
        vec![("ExprName", "Later")],
        "a quote inside a quoted annotation needs descending into as well"
    );
    let plain = source.rfind("Later = Later()").unwrap();
    assert_eq!(
        in_inner_quotes,
        nodes_within(&nodes, source, plain..plain + "Later".len()),
        "a forward reference resolves to the class the unquoted annotation names"
    );
}

#[test]
fn test_a_call_in_a_quoted_annotation_binds_as_it_does_unquoted() {
    let source = concat!(
        "from typing import Annotated\n",
        "def meta(n: int) -> str: ...\n",
        "quoted: \"Annotated[int, meta(1)]\" = 0\n",
        "plain: Annotated[int, meta(1)] = 0\n",
    );
    let dir = create_test_project(&[("c.py", source)]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("c.py", 2),
        &shutdown_request(99),
    ]);
    let nodes = responses[1]["result"]["nodes"].as_array().unwrap().clone();

    let calls: Vec<&serde_json::Value> = nodes
        .iter()
        .filter(|n| n["nodeKind"] == "ExprCall")
        .collect();
    assert_eq!(calls.len(), 2, "each annotation holds one call");
    assert!(
        !calls[0]["callSignature"].is_null(),
        "the quoted annotation's call needs a signature"
    );
    assert_eq!(
        calls[0]["callSignature"], calls[1]["callSignature"],
        "a call reached through the sub-model binds as one in the file's own AST does"
    );
}

#[test]
fn test_a_property_names_its_accessors() {
    let dir = create_test_project(&[
        (
            "hook.py",
            "from remote import Remote\n\
             \n\
             class Hook:\n\
             \x20   @property\n\
             \x20   def y(self) -> int:\n\
             \x20       return 1\n\
             \n\
             \x20   @property\n\
             \x20   def z(self) -> str:\n\
             \x20       return \"\"\n\
             \n\
             \x20   @z.setter\n\
             \x20   def z(self, value: str) -> None: ...\n\
             \n\
             \x20   @z.deleter\n\
             \x20   def z(self) -> None: ...\n",
        ),
        (
            "remote.pyi",
            "class Remote:\n\
             \x20   @property\n\
             \x20   def r(self) -> bytes: ...\n",
        ),
    ]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("hook.py", 2),
        &shutdown_request(99),
    ]);
    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();
    let by_id = |id: &serde_json::Value| types[&id.as_u64().unwrap().to_string()].clone();

    let property = |class_name: &str, member: &str| {
        let class = types
            .values()
            .find(|t| t["kind"] == "classLiteral" && t["className"] == class_name)
            .unwrap_or_else(|| panic!("expected a classLiteral for {class_name}"));
        let entry = class["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == member)
            .unwrap_or_else(|| panic!("expected member {member} on {class_name}"));
        let descriptor = by_id(&entry["typeId"]);
        assert_eq!(descriptor["kind"], "property");
        descriptor
    };
    let returns = |function: &serde_json::Value| {
        assert_eq!(function["kind"], "function");
        by_id(&function["returnType"])["display"].clone()
    };

    let read_only = property("Hook", "y");
    assert_eq!(returns(&by_id(&read_only["getter"])), "int");
    assert!(read_only.get("setter").is_none());
    assert!(read_only.get("deleter").is_none());

    let writable = property("Hook", "z");
    assert_eq!(returns(&by_id(&writable["setter"])), "None");
    assert_eq!(returns(&by_id(&writable["deleter"])), "None");

    let stubbed = property("Remote", "r");
    assert_eq!(returns(&by_id(&stubbed["getter"])), "bytes");
}

#[test]
fn test_class_members_list_each_name_once_with_the_attributes_its_methods_assign() {
    let dir = create_test_project(&[(
        "hook.py",
        "class Base:\n\
         \x20   def __init__(self) -> None:\n\
         \x20       self.inherited = 1\n\
         \n\
         class Hook(Base):\n\
         \x20   declared: str\n\
         \n\
         \x20   def __init__(self) -> None:\n\
         \x20       self.x = 1\n\
         \x20       self.declared = \"\"\n",
    )]);
    let responses = run_session(&[
        &initialize_request(dir.path().to_str().unwrap(), 1),
        &get_types_request("hook.py", 2),
        &shutdown_request(99),
    ]);
    let types: TypeMap = serde_json::from_value(responses[1]["result"]["types"].clone()).unwrap();
    let hook = types
        .values()
        .find(|t| t["kind"] == "classLiteral" && t["className"] == "Hook")
        .expect("expected a classLiteral for Hook");
    let members = hook["members"].as_array().unwrap();
    let member = |name: &str| members.iter().find(|m| m["name"] == name).unwrap();

    let mut names: Vec<&str> = members
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["__init__", "declared", "x"]);

    let x = member("x");
    assert_eq!(x["instanceAttribute"], true);
    assert_eq!(
        types[&x["typeId"].as_u64().unwrap().to_string()]["display"],
        "int"
    );

    assert!(member("declared").get("instanceAttribute").is_none());
}

#[test]
fn read_files_name_what_inference_read_and_not_the_rest_of_a_search_root() {
    // Indexing the project reads every Python file under its root, so the file left
    // unread sits in a search root outside it.
    let dir = create_test_project(&[
        (
            "proj/ty.toml",
            "[environment]\nextra-paths = [\"../libs\"]\n",
        ),
        ("proj/main.py", "from used import x\ny = x\n"),
        (
            "proj/nb.ipynb",
            r#"{"cells": [], "metadata": {}, "nbformat": 4, "nbformat_minor": 5}"#,
        ),
        ("libs/used.py", "x: int = 1\n"),
        ("libs/unused.py", "z: int = 2\n"),
    ]);
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let responses = run_session(&[
        &initialize_request(root.join("proj").to_str().unwrap(), 1),
        &get_types_request("main.py", 2),
        &get_types_request("nb.ipynb", 3),
        &get_read_files_request(4),
        &shutdown_request(99),
    ]);

    let read_files: Vec<String> =
        serde_json::from_value(responses[3]["result"]["readFiles"].clone()).unwrap();
    let path = |p: &str| root.join(p).to_str().unwrap().to_string();
    assert!(read_files.contains(&path("proj/ty.toml")), "{read_files:?}");
    assert!(
        read_files.contains(&path("proj/nb.ipynb")),
        "{read_files:?}"
    );
    assert!(read_files.contains(&path("libs/used.py")), "{read_files:?}");
    assert!(
        !read_files.contains(&path("libs/unused.py")),
        "{read_files:?}"
    );
    // Configuration discovery tries `pyproject.toml` before `ty.toml`.
    assert!(
        !read_files.contains(&path("proj/pyproject.toml")),
        "{read_files:?}"
    );
}
