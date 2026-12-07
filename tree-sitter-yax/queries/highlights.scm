(comment) @comment
((identifier) @variable (#set! priority 95))
((identifier) @constant.builtin (#eq? @constant.builtin "null"))
(integer) @number
(float) @number.float
(boolean) @boolean
(string) @string
(escape_sequence) @string.escape
[(path) (lookup_path)] @string.special.path

["type" "interface" "extends" "enum" "struct" "impl" "dyn" "for"] @keyword.type
(config_module_declaration name: (identifier) @type.definition)
(module_declaration name: (identifier) @module)
(module_declaration "recursive" @keyword)
"pkg" @keyword
(module_reference "input" @module)
(module_reference (identifier) @type)
((module_reference (module_reference (identifier) @module))
  (#set! priority 105))
(module_path ["input" (identifier)] @module)
(module_namespace (identifier) @module)
(family_declaration name: (identifier) @type.definition)
(family_declaration "for" @keyword.repeat)
(family_declaration parent: (identifier) @type)
(family_declaration "params" "(" (identifier) @variable.parameter)
(family_declaration "for" "(" (identifier) @variable.parameter "," (identifier) @variable.parameter)
(family_field ["path" "when" "evaluate" "entrypoint"] @property)
(module_route name: (identifier) @type)
(family_contribution name: (identifier) @type)
(row_parameter name: (identifier) @variable.parameter)
["param" "requires" "when" "family" "params" "within" "at" "entrypoint" "using" "contribute" "to"] @keyword
["module" "modules" "pub" "mod" "namespace" "from" "let" "in" "as"] @keyword
["if" "then" "else" "match"] @keyword.conditional
["include" "import"] @keyword.import
["::" "=" "->" "=>" "+" "++" "==" "!=" "&" "|" "?" "@"] @operator
["(" ")" "[" "]" "{" "}" "<" ">"] @punctuation.bracket
["." "," ";" ":"] @punctuation.delimiter
["..." ".." "_"] @punctuation.special
(method_access ":" @operator)

(type_alias name: (identifier) @type.definition)
(interface_declaration name: (identifier) @type.definition)
(struct_declaration name: (identifier) @type.definition)
(qualified_call name: (identifier) @function.method.call)
(enum_declaration name: (identifier) @type.definition)
((qualified_name . (identifier) @keyword) (#eq? @keyword "pkg"))
((qualified_name . (identifier) @module . (identifier)) (#not-eq? @module "pkg"))
(qualified_name (identifier) . (identifier) @module . (identifier))
(qualified_name (identifier) @type.definition .)
(enum_variant name: (identifier) @constant)
(enum_constructor type: (identifier) @type variant: (identifier) @constant)
(variant_pattern type: (identifier) @type variant: (identifier) @constant)
(pattern_binding (identifier) @variable.parameter)
(constructor type: (identifier) @type)
(compact_type_parameters) @type
(type_name) @type
((type_name) @type.builtin
  (#any-of? @type.builtin "bool" "int" "float" "str" "path" "any" "Bool" "Int" "Float" "String" "Path" "Package" "Json" "Dyn" "Self" "Module"))
["List" "Attrs"] @type.builtin

((identifier) @variable.builtin
  (#eq? @variable.builtin "self")
  (#has-ancestor? @variable.builtin method_definition interface_method))

(attribute_path (_) @property)
(type_field name: (_) @property)
(interface_field name: (_) @property)
(selection name: (_) @property)
(parameter name: (identifier) @variable.parameter)
(module_params (identifier) @variable.parameter)
(pattern_parameter alias: (identifier) @variable.parameter)
(method_parameters "self" @variable.builtin)


(binding name: (identifier) @function value: (lambda))
(attribute (attribute_path (_) @function .) value: (lambda))
(call function: (identifier) @function.call)
(call function: (selection name: (_) @function.call))
(interface_method name: (_) @function.method)
(method_definition name: (_) @function.method)
(method_access name: (_) @function.method)
(call function: (method_access name: (_) @function.method.call))
(interpolation ["${" "}"] @punctuation.special)
(computed_key ["${" "}"] @punctuation.special)
