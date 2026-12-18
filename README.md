# Yax

Yax is a gradually typed configuration language that compiles to ordinary Nix.
Give an attribute set reusable methods. Here, a color can shade itself by
shifting all three RGB channels.

```yax
interface Rgb {
  red: int,
  green: int,
  blue: int,
}

interface Color extends Rgb {
  shade(self, amount: int): dyn Rgb = {
    red: self.red + amount,
    green: self.green + amount,
    blue: self.blue + amount,
  },
}

let
  blue = Color {
    red: 64,
    green: 128,
    blue: 192,
  };
in {
  darker: blue:shade(-24),
  palette: [-24, 0, 24]:map(blue:shade),
}
```

`blue:shade(-24)` passes `blue` as `self`. The equivalent Nix call is
`blue.__methods.shade blue (-24)`. The palette passes the bound method to `map`, producing a `List<dyn Rgb>`
with a darker shade, the original RGB channels, and a lighter shade. Yax checks each channel and the shade amount
before Nix evaluates the palette.

- **Reuse contracts.** Interfaces describe the fields and methods a function
  needs. Compose interfaces, inherit method defaults, and share public types
  across packages. Calls to native Yax dependencies are checked automatically.
- **Match every case.** Tagged enums let you describe alternatives such as
  local and SSH deployments. Adding a variant flags every match that needs an
  arm for it.
- **Keep your Nix code.** Import an existing `.nix` file as `any` and check the
  fields you use with a cast. Paths, interpolation, lazy evaluation, and named
  arguments work with existing Nix modules and `callPackage`.

## Writing Yax

A value file contains one expression after its declarations. A type-only module may end after its declarations.
Importing the file gives you that value. For example, this file exports a
function.

```text
interface Options {
  enabled: bool,
  port: int,
}

options: dyn Options => {
  services.openssh.enable: options.enabled,
  services.openssh.ports: [options.port],
}
```

- **Types.** Use `bool`, `int` (signed 64-bit), `float` (64-bit floating point), `str`, `path`, `Package`, `any`,
  `List<T>`, `Attrs<T>` (string keys with values of type `T`), and structural records. A record annotation describes required
  fields and accepts extra fields. Declare named record shapes with `interface`.
  Use `type` to alias existing types, as in `type Port = int;`,
  `type Hosts = List<Host>;`, or `type View = dyn Named & dyn Ports;`. Aliases are
  file-local and can refer to later declarations.
- **Untagged unions.** `type GitScalar = str | bool | int;` accepts each of those Nix values directly.
  `List<GitScalar>` can mix them. `List<str> | List<int>` requires a homogeneous list.
  A field read must work on every alternative. Use `value as str` to narrow a union with a runtime check.
- **Values.** Write fields as `field: value` and separate them with commas.
  `{ host }` is shorthand for `{ host: host }`. Records support dotted and
  quoted keys. Select a computed string key with `den.hosts.${system}.${hostName}`.
  A literal string key retains the field’s declared type. A runtime key gives `T` on `Attrs<T>` and `any` on a structural record. Missing keys raise a Nix evaluation error.
  Float literals include `0.9`, `-1.25`, and `1e-3`. Adding an `int` and a `float`
  produces a `float`. A `float` annotation requires a floating-point value.
  Use `null` for the Nix null value, comma-separated lists, relative paths,
  and `if … then … else …`. Use `#` for line comments and `/* … */` for block comments.
- **Strings.** `"hello ${name}"` interpolates an Yax expression. Double-quoted strings
  accept JSON escapes and `\${name}` produces literal `${name}`. Indented multiline
  strings use Nix's `'' … ''` delimiters and indentation rules. Within them,
  `''${HOME}` passes a literal shell expansion through to the script. Interpolating
  a path or derivation retains its Nix store context. Quoted attribute names are static.
- **Functions and bindings.** Write `x => x` or `x: int => x + 1` and call it with
  `f(41)`. Parentheses around a single parameter are optional, and the formatter
  omits them. Use parentheses for two or more positional parameters. Write `(x: int, y: int) => x + y` for a curried function.
  Both `f(x, y)` and `f(x)(y)` apply two arguments, and `f(x)` can be
  passed around as a partial application. The checker infers return types. An unannotated parameter has type
  `any`. Names in a `let … in …` group share a scope and can be referenced
  before their definition. This version diagnoses cycles in bindings, aliases,
  and Yax imports.
- **Named arguments.** `{ lib, port: int ? 22, ... } => body` accepts a
  single attribute set. Fields are required unless they have a `?` default.
  Omit `...` to reject extra fields. Defaults are lazy and can refer to other
  parameters. Use `args@{ port ? 22, ... } => body` to also bind the set
  supplied by the caller. If `port` is annotated and supplied, `args.port` and
  `port` share the same lazy type check. If omitted, its default is available
  through `port` and the field stays absent from `args`. Nix's
  `builtins.functionArgs` sees the field names and which have defaults, so
  module systems and `callPackage` can supply them.
  If an `outputs` pattern would shadow a name the compiler needs, such as
  `builtins`, Yax emits a sibling `flake.yax-outputs.nix`. Publish it with the flake.
- **Search paths.** `<nixpkgs/lib>` resolves when Nix evaluates the result.
  `import <nixpkgs>` imports the resolved Nix expression and has type `any`.
  The standard resolver uses Nix's search path (for example, `-I`).
  A lexical `__findFile` takes precedence and can return any Yax value. A Den
  module can therefore use its injected resolver directly:

  ```text
  { __findFile, ... } => {
    kiln.gaming.includes: [<kiln/amethyst>]
  }
  ```

- **Local imports.** An `import ./ssh.yax` carries its inferred type into the
  importing file. An `import ./settings.nix` has type `any`. Use an expression
  such as `settings.port as int` to check a dynamic value. The compiler rejects
  a statically known mismatch before it writes output.
- **Lazy checks.** Generated functions check annotated arguments when Nix
  demands them. A record field or list element can be checked individually.
  Reading the SSH port leaves unrelated settings unevaluated.

### Generics and collections

Declare a type parameter on the interface when it belongs to every instance
field or method that uses it. Declare it on the method when each call gets to
choose a type.

```yax
interface Theme<T> {
  light: T,
  dark: T,
  pick(self, darkMode: bool): T = if darkMode then self.dark else self.light,
  map<U>(self, f: T -> U): dyn Theme<U> = Theme {
    light: f(self.light),
    dark: f(self.dark),
  },
}
```

`Theme { light: 100, dark: 30 }` infers `Theme<int>` from its fields.
Use `Theme<int> { ... }` to supply the argument explicitly. Conflicting
field types produce a diagnostic. A child can forward a parameter with
`interface NamedTheme<T> extends Theme<T>` or specialize it with
`interface RgbTheme extends Theme<dyn Rgb>`. A method signature without a
body requires an implementation for every type argument it declares.

The same syntax works on a plain record, and function expressions can bind
type parameters directly:

```yax
let
  singleton = <T>(x: T) => [x];
  theme = {
    dark: true,
    choose<T>(self, light: T, dark: T): T = if self.dark then dark else light,
  };
  pick = theme:choose;
in {
  backgrounds: singleton(pick("#ffffff", "#2e3440")),
  brightness: pick(100, 30),
}
```

Extracting a bound or unbound method preserves its type parameters.
`pick(100, 30)` infers `int`, and `pick<int>(100, 30)` supplies it explicitly.
Type arguments add no Nix function parameters. The [theme example](examples/generics/theme.yax)
uses the same bound method to build a string theme and an integer theme.

| Receiver | Methods |
| --- | --- |
| `List<T>` | `:map(f)`, `:filter(predicate)`, `:any(predicate)`, `:all(predicate)`, `:length()` |
| `List<T>` | `:fold(initial, (acc, item) => ...)` uses Nix’s strict left fold and returns the initial value for an empty list |
| `List<T>` | `:append(other)` concatenates two lists. `entries:toAttrs()` turns a list of records with `name: str` and `value: T` into `Attrs<T>` |
| Attribute set | `:keys()`, `:values()`, `:mapAttrs((name, value) => ...)` |
| Path or path string | `:readFile()` returns the contents as a `str`, `:readDir()` returns an `Attrs<str>` of entry kinds, and `:baseNameOf()` returns the final path component |
| String | `:replaceStrings(from, to)` takes two lists of strings. `:fromJSON()` returns `any` until you check its shape with `as` |
| Nix-convertible values | `:toJSON()` and `:toString()` use the corresponding Nix conversions. Nix reports conversion errors when it forces the value |

Write `left ++ right` to concatenate lists, `a == b` or `a != b` to compare values, and
`a + b` for numeric addition or string and path concatenation. With two string or
path operands, the left operand determines the result type. For example,
`./config + "/hosts"` gives a path, and `"source=" + ./config` gives a string
with Nix store context. Method and function application bind first, then `++`,
then `+`, then comparisons. Parenthesize nested comparisons.

The operator methods can also serve as callbacks. `[20, 21]:map(1:add)` gives
`[21, 22]`, and `kinds:filter("regular":equal)` keeps regular files.
`:different(other)` uses the same comparison as `!=`.

```yax
let
  files = ./scripts:readDir();
in files:keys():filter(name => files.${name} == "regular"):map(name => "bin/" + name)
```

For example, `hosts:filter(h => h.enabled):map(h => h.name)` checks the
predicate and carries the host type into both callbacks. Attribute-set
operations use Nix’s actual keys, including `__methods` when present.
A record with mixed value types, or an open interface that admits extra keys,
gives the callback a `any` value. An explicit
method takes precedence over a collection method of the same name.

### Enums and matches

```yax
enum DeployTarget {
  Local,
  Ssh { host: str, port: int },
}

target: DeployTarget => match target {
  DeployTarget::Local => "localhost",
  DeployTarget::Ssh { host, .. } => host,
}
```

Construct values with `DeployTarget::Local` or
`DeployTarget::Ssh { host: "builder", port: 2222 }`. A match must handle
every variant or end in a wildcard arm such as `_ => "unknown"`. Pattern fields
bind names in their arm. Use `..` to skip the remaining payload fields.
Parenthesize a constructor with a payload when using it directly as the scrutinee.

The Nix representation is an ordinary attrset such as
`{ __tag = "Ssh"; host = "builder"; port = 2222; }`. Handwritten Nix can also
construct those values. Casting a dynamic value to the enum checks the tag on
demand and checks each payload field when it is read. Only `__tag` is reserved
in the payload. Inside Yax, each enum is a distinct type, and `pub enum`
makes it available to a type import.

### Interfaces and methods

An interface describes required fields and methods. Use `extends` for one or
more parent interfaces and `&` when a consumer needs several structural
contracts. An ordinary record can satisfy an interface by its shape.

```text
interface HasPort {
  port: int,
}

interface PortRange extends HasPort {
  portAt(self, offset: int): int = self.port + offset,
}

interface Named {
  name: str,
}

interface Service extends Named, PortRange {}

let
  ssh = Service { name: "ssh", port: 22 };
  next = s: dyn Named & dyn PortRange => s:portAt(1);
in next(ssh)
```

`Service { ... }` checks the supplied fields, preserves extra fields, and
installs inherited defaults. A signature without a body requires an
implementation. Supply a method with `portAt(self, offset) = ...` in the
literal. Overrides inherit omitted argument and return types from the
signature. Plain record literals can define methods too. A cast such as
`import ./host.nix as dyn Service` checks the existing value lazily. Default
implementations belong to construction.

| Yax | Meaning | Nix for a variable `a` |
|---|---|---|
| `a.b(p)` | Call the ordinary function attribute | `a.b p` |
| `a:b` | Take the method bound to `a` | `a.__methods.b a` |
| `a:b(p)` | Call that bound method | `a.__methods.b a p` |
| `a::b` | Take the unbound implementation | `a.__methods.b` |
| `a::b(other, p)` | Use the implementation from `a` with `other` as its receiver | `a.__methods.b other p` |

A method and an ordinary field can share a name. Nix code can implement or
consume this same `__methods` attribute set directly. When a method has only
`self`, invoke it with `a:b()`; Yax passes Nix `null` for the empty argument list.

Repeated field requirements and method signatures must agree. A default
inherited twice through a diamond is shared. If two parents supply different
defaults for the same method, supply an explicit implementation in the child
interface or in the constructor. Use `pub` to expose interfaces and aliases from a declared module.
Cyclic type declarations are diagnosed. Compiled values and their method types
can cross local Yax imports.

An unbound method keeps the selected implementation and its lexical captures.
Its new receiver must have the same concrete type. Two evaluations of one
method-bearing literal share a type. Two separate literals each define their
own type. Through a `dyn Backend` parameter, use a bound method or write
`fleet:map(b => b:endpoint())`.

### Named receivers and dispatch

`struct SshBackend { host: str }` gives values constructed in different
modules the same concrete type. Use `impl SshBackend { ... }` for inherent
methods or `impl Backend for SshBackend { ... }` to check an interface
implementation. Enums accept both forms. Inside an enum method, `self` can
be matched or queried for a field common to every variant.

An interface can declare an associated type with `type Output;`. Each
implementation supplies it with a definition such as `type Output = str;`.
`Self` names the implementing type. A method whose first parameter is
`self` is an instance method. Omit `self` for an associated method and call
it on the type, as in `GitHubArchive::resolve(ctx)`. See [typed inputs](#typed-inputs).

When two interfaces implement the same method name, qualify the call with
`Backend::endpoint(server)` or `<SshBackend as Backend>::endpoint(server)`.
A parameter of type `dyn Backend` sees the interface members. A function
like `<T: Backend>(server: T) => server` also preserves the concrete return
type, so its caller can still read `host`. See the [fleet backend example](examples/backends.yax).

The [hosts example](examples/interfaces/hosts.yax) uses both bound and unbound
methods. Run `yax compile examples/interfaces/hosts.yax` and
`nix-instantiate --eval --strict --json examples/interfaces/hosts.nix`.

### Nix modules

A named Yax module compiles to a Nix module function. Its argument pattern
controls the names available in its body. Several declarations can share a file.

```yax
import type { Lines } from input::std::options;

pub module pkg::shell::Schema {
  options: { shell.banner: Lines {} },
}

pub module pkg::shell::Defaults {
  shell.banner: "Development shell",
}

pub module pkg::shell::Configuration {
  include [pkg::shell::Schema, pkg::shell::Defaults];
}
```

A package can return `pkg::shell::Configuration` in `outputs`, for example
as `nixosModules.default`. Another native package can refer to the public
declaration as `input::policy::shell::Configuration`. Register public names
with `pub namespace` or recursively with `pub recursive namespace features;`. Inside a
module, `include from pkg::features::machine;` imports every public
configuration module beneath that namespace, including its subnamespaces. A
named module contributes once per Nix evaluation even when several imports
reach it.

Use `module { ... }` for an inline module. It can capture surrounding bindings.
Use `module({ config, ... }) { ... }` to read the destination's configuration.
Bare fields define options' values. A body with an `options:` declaration puts
its definitions under `config:`. An optional argument interface, as in
`module Root({ inputs, ... }: ProjectArgs)`, extends `Module<C>` and
applies to its import tree. A child can declare a narrower set of requirements.

Import option policies from `input::std::options`. A bare policy declares an
option. Use `Opt { policy: Str {}, default: "vi", description: "Editor" }`
to supply metadata. A policy can come from a binding or another package.
`OptionPolicy<Write, Read>` checks defaults and assignments against `Write`.
Reads through `config` have type `Read`. For example, `JoinedLines {}`
accepts `List<str>` and returns `str`. The module evaluator handles conditions,
priority and ordering before calling the policy's merge method. See the
[standard policies](src/stdlib/options.yax) for the public interface and the [Paragraphs package](examples/policies/text.yax) for a custom implementation.

`Submodule` and `AttrsOfSubmodules` create nested evaluations.
For example, `AttrsOfSubmodules<HomeArgs> { modules: [HomeSchema] }` supplies
a base module and argument contract to each named home. Both constructors also
accept `specialArgs`. `DeferredModule` stores module contributions for later
selection.

A module can declare a freeform attribute set alongside named options.

```yax
import type { Boolean } from input::std::options;

module Settings({ lib, ... }) {
  freeformType: lib.types.attrsOf(lib.types.json),

  options: { enable: Boolean {} },

  config: {
    enable: true,
    theme.palette: ["#202020", "#eeeeee"],
    theme.contrast: 1.25,
  },
}
```

Here `enable` requires a Boolean. Other top-level keys accept recursive `Json`
values, including nulls, scalars, paths, lists and records. Use
`lib.types.attrsOf(lib.types.anything)` for unrestricted values.
The checker also recognizes `pkgs.formats.json({}).type` in option declarations.
When consuming a pinned Nix submodule, Yax uses its declared options and its
freeform element type. A freeform plugin setting needs a per-key declaration
only if you want a narrower contract for that key. Freeform values with opaque
Nix types retain their runtime checks. In a foreign freeform submodule, a declared option such as
`settings.window.width` keeps its own type. Sibling keys such as `settings.window.padding` use the freeform contract.

Run `yax check examples/modules --module pkg::root::Configuration` to check a
specific evaluation. Yax combines declarations and reads at each destination.
A standalone leaf can retain requirements until a root selects it. For a foreign
Nix import, known Yax declarations still constrain writes. The named-root check
reports writes whose declarations are opaque. Arbitrary Nix selections and
custom merge or apply functions require evaluation for their full behavior.

The [modules example](examples/modules) defines Alice's and Bob's homes in
separate contributions. The flake check evaluates the exported module with
Nixpkgs and checks the merged values.

### Checking a foreign module evaluator

Use `evalModulesWith(evaluator, { modules: [Editor], ... })` when a library
accepts a module list and exposes the resulting `.options`. The checker
resolves the evaluator from locked inputs or a local import, then checks each
native module against that evaluation's options. Supply a literal module list
and evaluator arguments that can be resolved during checking. At runtime the
call returns the evaluator's original result.

The [Nixvim example](examples/nixvim/package.yax) evaluates one editor with
`inputs.nixvim.lib.evalNixvim`. Its standalone package and Home Manager module
share the resulting `.config.build.package`. Run `yax check examples/nixvim`
to try it, or build it with `nix build "$(yax flake-ref examples/nixvim)"`.

For `home.packages: [pkgs.sdrpp]`, the checker resolves the referenced
attribute in the evaluator's package set and checks it against `List<Package>`.
Package contracts accept derivations and store paths. Nix retains the upstream
merge and validation rules. Nested Nix `either` options produce Yax unions.
String literals assigned to a `strMatching` option such as
`networking.hostName` go through its pinned predicate during checking.
A computed string goes through that predicate during Nix evaluation. Hovering
an option with a known checking context shows its upstream pattern.

A package can describe an upstream library's custom option types with `package.optionTypes: ./option-types.nix`.
The file receives `{ lib }` and returns functions keyed by the Nix type's functor name. Each function receives the
original option type and returns a Nixpkgs type describing its accepted values. For example, a library whose
`pluginId` type accepts identifiers can declare its string contract with the following file.

```nix
{ lib }: { pluginId = _: lib.types.str; }
```

The checker inherits these contracts through native package inputs. Each adapter receives its declaring package's
pinned `nixpkgs.lib`. Declare a contract once in the package that integrates the upstream option. If two independent
inputs supply a contract for the same type, the checker reports the conflict when that type is used. A local
`package.optionTypes` entry can resolve it. Nix still applies the original predicates and merge functions. Yax also
distinguishes the input and result of Nix coercions and checks record fields inside lists of submodules.

### Parameterized module families

The [fleet package](examples/families/fleet.yax) declares its inventory once.
Each host supplies a list of users. The same login can appear on different
hosts, and each user selects a module through its `entrypoint` field.

```yax
param(host: Host)
  from config.inventory;

param(user: User)
  requires { host }
  from host.users
  entrypoint user.entrypoint;

family Systems requires { host } {
  path: systems[host.hostName],
  evaluate: args => nixpkgs.lib.nixosSystem({ modules: args.modules }),
}

family Homes in Systems requires { user } {
  when: user.manageHome,
  path: "home-manager".users[user.login],
}
```

A parameter source has type `List<T>`. Requirements bring their dependencies
into scope, so the home uses the current host's users. The expression in
brackets supplies a string key. Each key must be unique within its enclosing
family instance.

An included module can declare `family Homes in Systems requires { user }`
even when the including module declares `Systems` and `user`. Yax resolves
parents and parameter types across the composition and reports missing
declarations, duplicates and cycles.

When inspecting Nix options, Yax can use known inventory fields in settings
like `home.homeDirectory: "/home/${user.login}"` and
`nixpkgs.system: host.system`. Two entries using the same module can therefore
select different platforms. If a setting that determines the package set
depends on an unknown runtime value, Yax still rejects checks that need that
package set.

A parameter entrypoint routes its definitions with `to`. For example,
this module creates a NixOS account for the user who selected it. It also
enables Git in that user's home when the fleet creates one.

```yax
module Personal params(user: User) {
  to Systems {
    users.users[user.login]: { isNormalUser: true },
  }

  to Homes { programs.git.enable: true }
}
```

Two users selecting `Personal` get two accounts. A server login with
`manageHome: false` still gets its account. A shared host contribution such as
`to Systems { hardware.rtl-sdr.enable: true }` applies once to the
host. Module arguments come from the destination. In
`to Homes({ config, ... })`, `config` is the Home Manager
configuration and `user` is the inventory row.

Yax checks each contribution against the options available at its destination,
including fields below a computed account name. It follows native module
references through inventory lists, imports and conditionals. A selector whose
possible modules cannot be determined produces a diagnostic. A family may also
have its own `entrypoint` for a module whose ordinary settings apply directly
at that destination.

The example passes the module list to the pinned `nixpkgs.lib.nixosSystem`
and imports the pinned Home Manager NixOS module in the system family. Removing
that import makes the home destination invalid. Yax queries the evaluator's
option metadata for the paths used by the program. The checker stores contracts
from pure evaluations as JSON in the Nix store. Its index under
`$XDG_CACHE_HOME/yax/option-contracts` (by default `~/.cache/yax/option-contracts`)
lets a fresh CLI or editor process reuse a contract without starting Nix.
For statically selected inputs, the key covers their transitive lock graph,
including resolved `follows` edges. An unrelated plugin pin can change without
invalidating the Home Manager declarations. Passing the whole input set to an
evaluator keeps every visible input in scope. Hosts can reuse individual option
lookups across different sets of requests when the module composition, evaluator
arguments, demanded type shape, and relevant inputs match. The key also covers
supported local Nix imports and their transitive contents. Configuration values
read by Nix during discovery participate in reuse. Literal predicates have a
separate cache. Sibling submodules that share a parent evaluator
can be inspected together while keeping their own option types and predicates.
A store garbage collection can reclaim
a contract. The next check recreates it. Evaluators that need live files or
environment variables use the ordinary Nix query. Foreign modules must expose a uniform schema for a family.
Unsupported foreign option types and reads through an unknown `apply` cannot
be certified. Nix still evaluates option values, priorities, and merge functions.

```sh
yax check examples/families
nix eval --json "$(yax flake-ref examples/families)#nixosConfigurations.nixframe.config.home-manager.users.manuel.programs.zathura.extraConfig"
```

## Install or develop with Nix

From this checkout, `nix build` builds the CLI and LSP, and
`nix run . -- --help` runs the CLI. Use `nix develop` for Cargo, rustc, rustfmt,
Clippy, and Nix. With direnv’s shell hook enabled, run `direnv allow` once to
activate that shell when you enter the project.

For a local checkout at `~/src/yax`, add this input to your dotfiles’
`flake.nix`. Adjust the absolute path for your account. A published Git flake
URL can replace the local path.

```nix
inputs.yax = {
  url = "path:/home/manuel/src/yax";
  inputs.nixpkgs.follows = "nixpkgs";
};
```

In a Home Manager module with `inputs` and `pkgs` in scope, add the package to `home.packages`.

```nix
home.packages = [ inputs.yax.packages.${pkgs.stdenv.hostPlatform.system}.default ];
```

The same package can go in `environment.systemPackages` on NixOS. When you
update the local compiler, refresh the consumer’s lock with
`nix flake update yax`. For a committed local checkout,
`git+file:///home/manuel/src/yax` restricts the input to Git source files.

## Try the fleet example

The fleet is a source-only Yax package. Its SSH policy is another Yax package,
and its inventory is a handwritten Nix flake. The example has a lockfile and
uses local inputs so it runs offline.

```sh
cargo build --locked
target/debug/yax check examples/fleet
ref=$(target/debug/yax flake-ref examples/fleet)
nix eval --offline --json "$ref#nixosModules.default.services.openssh"
```

The result is `{"enable":true,"ports":[2222]}`. Changing the policy call to
`policy.lib.ssh({ enabled: true, port: "2222" })` produces an error at the
string in the fleet source. A Nix-only consumer can use the release produced
by `yax export examples/fleet -o release` as an ordinary flake input.
[Fleet](examples/fleet/package.yax) · [Service and its public contract](examples/fleet/policy/modules/service.yax) · [Nix inventory](examples/fleet/inventory/flake.nix)

For a single-file migration, try the legacy example. It imports settings from a
hand-written Nix file, checks the port, and adds an offset.

```sh
target/debug/yax compile examples/legacy/service.yax
nix-instantiate --eval --strict --json examples/legacy/service.nix
```

## Packages and public types

A native package starts at `package.yax`. It evaluates to a record with an
`outputs` function. During dependency discovery Yax evaluates the `package`,
`inputs` and `export` fields. A local helper can compute an input URL. Nix
reports recursion if evaluating a requested value depends on itself.

```text
import type { SshOptions } from input::policy::contracts::ssh;

{
  package.name: "fleet",
  package.version: "0.2.0",
  inputs.policy: {
    git: "https://example.org/policy.git",
    version: "^1.4",
  },
  inputs.inventory: {
    kind: "flake",
    url: "github:example/inventory",
  },
  export.flake: true,
  outputs: { policy, inventory, ... } => {
    nixosModules.default: policy.lib.ssh(inventory.lib.laptop as dyn SshOptions),
  },
}
```

- Every file can access its package's direct inputs by name. Use `input::tools` when a local binding shadows `tools`. An exported module closes over those inputs, including any `follows` overrides. Its destination still supplies `config`, `pkgs`, and other module arguments.
- Native inputs carry their public output types automatically. `import type` introduces names for annotations and casts. An ordinary Nix flake enters as `any`.
- Declare a module with `namespace ssh;` or publish it with `pub namespace ssh;`. The root's `contracts` module lives in `contracts.yax`, and its `ssh` child lives in `contracts/ssh.yax`. Use `pub struct`, `pub enum`, `pub interface`, or `pub type` to export a declaration. Use `pub import type { SshOptions } from pkg::contracts::ssh;` to re-export it.
- A type import makes public structs, enums, and contracts available to the checker. Implementations belong to the concrete type’s package. The exporter includes their Nix code in a companion module, including when the declaring Yax file contains only declarations.
- `pkg::contracts::ssh` names a module. `pkg/assets/icon.svg` names a file relative to the owning package. `import pkg/config/defaults.nix` loads a value. Both filesystem paths rebase when compiling with `-o`.
- Yax infers output signatures, including function arguments and results. For an explicit contract, use a checked cast such as `lib.parse: (import ./parse.nix) as Parser` with `type Parser = str -> int;`. A trusted Nix input declaration can instead set `inputs.inventory.trusted: "./inventory-types.yax"`, where that file declares an `Outputs` interface. A version-1 interface JSON artifact is also accepted there. Trusted declarations are assertions by the author.

### Publishing a directory of modules

In this `package.yax`, `Machine` selects the network configuration for a NixOS module output.

```yax
pub recursive namespace features;

pub module Machine {
  include from pkg::features::network;
}

{ outputs: _ => { nixosModules.default: Machine } }
```

Like `pub namespace features;`, the recursive form loads `features.yax` when present.
It also loads the files under `features/`, and the directory can stand on
its own. Both forms keep the declared name in the namespace. For example,
`features/network/ssh.yax` has the namespace `pkg::features::network::ssh`.
The following declarations share that namespace.

```yax
import type { Boolean } from input::std::options;

pub interface Settings { enable: bool }

pub module OpenSSH {
  options: { fleet.ssh.enable: Boolean {} },
  config: { fleet.ssh.enable: true },
}
```

The import in `Machine` includes `pkg::features::network::ssh::OpenSSH`.
A caller can import `Settings` separately with
`import type { Settings } from pkg::features::network::ssh;`. A downstream
Yax package can import the same configuration modules with
`include from input::policy::features::network;`. A bare namespace
such as `include from network::services;` is relative to the file's
module namespace. Selection follows whole name segments in sorted order.

Recursive lookup skips filenames beginning with `_`, hidden files
and directories, and nested packages. Explicit declarations such as
`pub module pkg::services::OpenSSH` keep their absolute public name when
the file moves. Namespace imports follow the published name. Two declarations
claiming the same public name produce an error with both source locations.

### Typed inputs

A provider exports a struct implementing `InputKind`. Import that type
from a native package and construct it directly in `inputs`. The consumer
receives the associated `Output` value.

```yax
import type { GitHubArchive } from input::archives;

{
  inputs.archives: Yax { path: "./archives" },
  inputs.docshow: GitHubArchive {
    repo: "mbrea-c/docshow.nvim",
    rev: "f17e67757bc7592d74eacba78f0bf08bafe3fbdd",
  },
  outputs: { docshow, ... } => { url: docshow },
}
```

See [the archive provider](examples/input-kinds/archives/package.yax)
and [the standard interfaces](src/stdlib/inputs.yax). The resolver batches
requests by nominal type and `scope(self)` (default `"default"`). Its
associated method `resolve(ctx)` maps every request path to one entry
of type `Locked`. Several paths can share an entry. Yax records those
selections inline under `scopes` in version 2 of `yax.lock`. Export calls
`materialize(lock, ctx)` with the selected data and any `buildHooks(lock)`.
Keep request and lock data JSON-compatible and free of credentials.

Inside a custom constructor, `lockFiles.cargo: "Cargo.lock"` declares a
native file relative to the requesting package. Yax records its path and
digest and passes the text to the resolver under `ctx.lockFiles` by request
path and name. Materialisation receives `ctx.lockFiles.cargo`. A dependency
such as `inputs.tool.follows: "tool"` supplies `ctx.deps.tool`. Both
`lockFiles` and `inputs` are reserved for this metadata.

Run `yax lock` and `yax export -o release` from `examples/input-kinds`
to try this offline. The example constructs a URL from a supplied revision.

Typed inputs can follow other declared inputs. Yax resolves the upstream
scope first. During resolution, `ctx.deps.<request>.<edge>` contains the
followed type's locked data. During materialization, `ctx.deps.<edge>`
contains the corresponding output. Updates invalidate dependent selections.
Each `resolve` call still binds exactly the declared requests.

A provider can implement `source(self)` to request a Git tree or a registry
archive. See the [registry adapter](providers/cargo/registry.nix). A
`metadata(self)` entry maps a reader name to a declared file, or `""` when
the reader needs no project source. Yax loads `<name>.nix` from the provider,
builds the derivation and passes its JSON `facts` into `ctx.metadata.<name>`.
A reader can also supply `generated` files keyed by relative path with a
provider-defined invalidation `key` and the native `text`. Only declared,
absent files can be generated. The consumer lock records them once per scope.

### Git sources

Use `Git { url: "https://…" }` for a plain source tree. It exposes
`outPath`, `rev`, `shortRev` and `narHash`. Yax pins the same revision for
provider file reads and the exported Nix non-flake input. Use
`Yax { git: "https://…" }` when you want to load a repository’s Yax package.

### Rust packages

[Cargo](providers/cargo/package.yax) selects one package per request. Import
the provider from a local directory or a Yax Git input. A single project
can use local, Git and registry sources together.

```yax
import type { Cargo, RustToolchain } from input::cargo;

{
  inputs.cargo: Yax { path: "./providers/cargo" },
  inputs.nixpkgs: Flake { url: "github:NixOS/nixpkgs/nixos-unstable" },
  inputs.rust: RustToolchain {
    version: "1.92.0",
    components: ["rustfmt", "clippy"],
  },
  inputs.tools: Cargo { inputs.toolchain.follows: "rust" },
  inputs.search: Cargo { crate: "ripgrep", version: "^14" },
  inputs.repo: Git { url: "https://github.com/mbrea-c/docshow.nvim" },
  inputs.preview: Cargo {
    inputs.src.follows: "repo",
    manifest: "typst-preview/Cargo.toml",
  },
  outputs: inputs => let
    system = "x86_64-linux";
    pkgs = inputs.nixpkgs.legacyPackages.${system};
    app = inputs.tools:withOverrides(p => {
      buildInputs: [p.openssl],
      nativeBuildInputs: [p.pkg-config],
    });
    linux = app.bySystem.${system};
  in {
    packages.x86_64-linux.default: linux.bin.server,
    packages.x86_64-linux.client: linux.bin.client,
    packages.x86_64-linux.rg: inputs.search.bySystem.${system}.bin.rg,
    devShells.x86_64-linux.default: pkgs.mkShell({
      inputsFrom: [linux.bin.server],
      packages: [linux.toolchain],
    }),
  },
}
```

This assumes a local package with two binary targets, `server` and `client`.
`withOverrides` returns a lazy variant and leaves the original intact. Both
variants use the same source, lock and toolchain. The callback receives the
package set for the selected system. The provider combines overrides with
a shallow merge. Use `env`, `postInstall` or `cargoTestFlags` for project
settings. `inputs.tools.source` exposes the original tree.

| Field | Meaning |
| --- | --- |
| `manifest` | Workspace root manifest relative to the source. Defaults to `Cargo.toml` beside `package.yax`. |
| `package` | Cargo member name. Use one input for each member. Members of a workspace share its native lock. |
| `git` | Git URL. Optionally supply `branch` or a full `rev`. Use `inputs.src.follows` instead when sharing a `Git` input. |
| `crate`, `version` | Published package name and semver requirement. Selects the highest matching non-yanked release. Use `=14.1.1` for an exact version. |
| `registry` | Git index URL or `sparse+https://…/`. Defaults to crates.io. Use public endpoints and keep credentials out of URLs. |
| `toolchainVersion` | Override project Rust selection, or check the version supplied by `inputs.toolchain.follows`. |

Yax records the selected release, URL, archive checksum and unpacked tree
hash in `yax.lock`. Use `yax update search` to reselect within the range.
The registry adapter interprets the index and download URL templates.
An earlier checkout used a built-in release constructor. Replace that pair
of source and package inputs with one `Cargo { crate: "…", version: "…" }`.

**Native locks.** A workspace's existing `Cargo.lock` stays authoritative.
If missing, `yax lock` runs Cargo in an isolated copy. It saves the generated
file under the scope's `generated` field in the consuming `yax.lock`. Yax
checks the manifests on replay and installs the saved lock into the build
tree. It leaves the original source untouched. Run `yax lock` after editing
manifests, adding targets or replacing a native lock. Changing a function
body alone requires no relock. Git dependencies inside `Cargo.lock` can
require extra vendoring configuration.

**Rust selection.** A followed toolchain wins, then `toolchainVersion`,
then a workspace `rust-toolchain.toml` or `rust-toolchain`, then pinned
nixpkgs. The provider checks the selected package's `rust-version`. Specific
versions use a pinned rust-overlay. A toolchain's `targets` installs
additional standard libraries. The system selects where the compiler runs.
Cargo's build target is a separate setting. Metadata runs offline with
the chosen Cargo in a Nix derivation.

Try the [Cargo example](examples/cargo/package.yax) from this checkout.

```sh
yax build --package examples/cargo
./result/bin/hello
```

### Caching compiled Rust libraries

Call `:withCrateCache()` on a Cargo output to build a variant with a separate
Nix derivation per eligible library. Source, lock and toolchain selection stay
the same. The ordinary variant works on builders without recursive Nix.

```yax
outputs: inputs => let
  fast = inputs.tools:withCrateCache();
in {
  packages.x86_64-linux.server: fast.bySystem.x86_64-linux.bin.server,
  packages.x86_64-linux.plain: inputs.tools.bySystem.x86_64-linux.bin.server,
},
```

This requires a sandboxed Linux builder with the experimental `recursive-nix`
feature enabled and advertised. On a dedicated builder, the corresponding
`nix.conf` settings are

```ini
extra-experimental-features = recursive-nix
extra-system-features = recursive-nix
```

Cargo schedules the build, runs build scripts and links the binary. The
[wrapper](providers/cargo/compiler.py) caches non-incremental Rust libraries
when it can provide the compiler, arguments, crate sources, generated files
and transitive dependency artifacts to the [child](providers/cargo/crate.nix).
Proc macros, native linking, and libraries with untracked inputs stay in the
parent. A second compiler wrapper in overrides is rejected. Set
`env.YAX_CRATE_CACHE_LOG: "1"` in `withOverrides` to log the store paths.

A cold build can take longer. Reuse requires matching inputs and retained
store paths. Remote substitution of nested outputs has not been verified.

### Python packages

The [Uv provider](providers/uv/package.yax) reads `pyproject.toml` and
uses the workspace's `uv.lock` if present. Otherwise, `yax lock` runs uv in
an isolated copy and stores the generated `uv.lock` in the consumer's
`yax.lock`. Select a workspace member with `package` and choose its Python
version, extras and groups. uv2nix builds the environment for each system.

```yax
import type { Uv } from input::uv;

{
  inputs.uv: Yax { path: "./providers/uv" },
  inputs.nixpkgs: Flake { url: "github:NixOS/nixpkgs/nixos-unstable" },
  inputs.app: Uv { python: "3.13" },
  outputs: inputs => let
    app = inputs.app.bySystem.x86_64-linux;
  in {
    packages.x86_64-linux.default: app.bin.hello,
    packages.x86_64-linux.env: app.env,
    packages.x86_64-linux.pythonPackage: app.package,
  },
}
```

Run `yax build --package examples/uv`, then `./result/bin/hello`.
The [example](examples/uv/package.yax) includes a console script and a
locked third-party dependency.

### Provider tests

Run `nix develop -c cargo test --test inputs -- --include-ignored` to exercise
the real provider builds, including a crates.io download. The Nix package
build runs the offline tests with an isolated store. Run `python3 benchmarks/cargo.py`
for the vendoring check.

To test nested builds without changing the host daemon, run the following
on x86_64 Linux with user namespaces available. The test creates a temporary
sandboxed Nix store and copies the build inputs from the host. Use
`--compare` to include ordinary and Crane builds. The reported final build
times exclude input preparation, including Crane’s dependency build.

```sh
nix develop -c cargo build --locked
nix develop -c python3 benchmarks/compiled.py --jobs 1 --compare
```

### Resolution and locking

Use `path: "./policy"` for a working copy. A Git dependency accepts an optional
`dir` for a package in a subdirectory, and one of `rev` (full commit hash),
`branch`, or `version` (a SemVer requirement on release tags such as `v1.4.2`).
With no selector Yax resolves the Git default branch. Input names are local
aliases. The root `yax.lock` records Git revisions and source hashes, local
source snapshots, package bindings, and the lock graph for native Nix inputs.
Local path dependencies reflect working-tree edits.
Each native package sees its own resolved dependencies in `input::self.inputs`,
including `follows` replacements. A consumer can inspect the same bindings through
`input::provider.inputs` and the provider's output set through `input::provider.outputs`.

`yax lock` retains matching pins. `yax update policy` refreshes a named input
and its dependencies. Without names, `yax update` refreshes the whole graph.
An update checks the resulting package signatures before replacing the lockfile.
It prints each added, updated, or removed input to stderr, with the old and new
revisions for updates. If the pins already match, it prints `Already up to date`.
Commit `yax.lock` for reproducible Git and Nix inputs.

Compatible version ranges for the same Git origin and subdirectory share a
release. Independent incompatible requirements may use different releases.
Set `shared: true` on a requirement to demand a single compatible release.
The resolver reports the paths of conflicting requirements.

A root can bind a transitive dependency to one of its own inputs with
`inputs.policy.inputs.helpers.follows: "helpers"`. Yax checks the signatures
used by the policy against that replacement. Nix flake inputs also support
nested `inputs` and `follows` declarations. For example,
`inputs.fibrous.follows: "weave/fibrous"` uses the revision already selected
by the external `weave` flake. The exported Nix lockfile records the follow path. A plain Nix consumer that
substitutes another dependency after publication owns that substitution.

### Preparing and publishing

```sh
yax lock
yax check
yax build hello
ref=$(yax flake-ref)
nixos-rebuild build --flake "$ref#laptop"
yax export -o release
```

`flake-ref` prepares the tree outside the checkout, adds it to the Nix store
and prints a reference for Nix commands. Yax checks the snapshot once and emits
both the Nix files and their public interface from it. An unchanged package
reuses its prepared store path. The cache accounts for the compiler, lockfile,
local dependencies, and dirty or untracked source files. A package whose option
checks depend on live files or the environment is checked again on each run.

A release directory contains
`flake.nix`, Nix's lockfile when there are flake inputs, compiled packages and
their assets, and `yax-interface.json`. The flake also exposes that interface as
`yaxTypeSignatures`. Publish the directory as a flake tarball or Git tree for
a consumer with only Nix installed.

For distribution from the source Git URL, set `export.flake: true` and
run `yax compile` in the package root. Commit the generated release files, and
use `yax compile --check` in CI to detect drift in either Nix or interface
metadata.

### Inspecting a package

From the directory containing `package.yax`, run `yax info inputs` to see the package
name, version and input tree. Use slash-separated paths to inspect a dependency
or trace a `follows` edge to its target. `yax info outputs` lists the outputs this
package exports and their inferred types.

```sh
yax info inputs --package examples/cargo
yax info inputs hello --package examples/cargo
yax info inputs hello --package examples/cargo --json
yax info inputs home-manager/nixpkgs --package examples/families
yax info outputs examples/cargo --json
```

For the Cargo example, `info inputs hello` lists the package version and both
targets, `bin.hello` and `bin.wave`. In `info outputs`, the names are `default` and
`wave` because those are the names the example exposes under each system.

`info inputs --json` nests inputs under `inputs` and represents aliases as
`{ "follows": "path" }`. Selecting an alias returns the target's metadata
and the followed path. For typed inputs, `request` contains the effective
constructor fields, `entry` identifies the selected entry and `locked` holds
its provider-defined data. `info outputs --json` returns nested attributes with type
names at the leaves. Yax asks Nix for the keys of dynamic `Attrs<T>` outputs
without building the packages.

The input tree aligns each name with its kind, pin and source. Aliases show
the target's kind and a `follows` path. In a terminal, colors distinguish
kinds, pins and output types. Use `--color never` to disable highlighting or
`--color always` to keep it in a color-aware pager. The default respects
`NO_COLOR` and `TERM=dumb` and disables color in pipes. JSON is always plain.

Neither command rewrites `yax.lock`. Inspection can fetch pinned sources and
run the usual provider checks. Run `yax lock` first if a pin is missing or stale.

### Commands

| Command | Behavior |
| --- | --- |
| `yax check [file-or-directory]` | Check a package or a standalone value file and print its inferred type. |
| `yax info inputs [input] [--package dir] [--json]` | Inspect the dependency tree or a single resolved input. |
| `yax info outputs [dir] [--json]` | List exported names and inferred types. |
| `yax lock [directory]` | Resolve the authoring lock, preserving matching pins. |
| `yax update [input …] [--flake dir]` | Refresh and check selected inputs. |
| `yax build [output] [--package dir] [-- nix-options…]` | Build an output from the prepared package. |
| `yax flake-ref [dir]` | Print a store reference for use with Nix. |
| `yax export [dir] -o release [--check]` | Publish or verify a portable flake. |
| `yax compile [file.yax] [-o out.nix] [--check]` | Generate or verify Nix. In a native package root the default entry is `package.yax`. |
| `yax fmt [file.yax …] [--check]` | Format or check source. Use `yax fmt -` for standard input. |
| `yax lsp` | Start the language server on standard input/output. |

During a check, Yax prints package names and elapsed time to stderr. When it
needs Nix to evaluate options, it names the module or family. Family names include
both their package and declaring module on the same line as the action.
Use `yax check -v` to see each query with its source location, option paths and
counts on indented lines. Use `yax check -q` to suppress progress. The inferred
type goes to stdout.
The same progress flags work when preparing a package for `build` or `flake-ref`.

A direct Nix-flake-style `flake.yax` entry is also supported. It uses the
ordinary Nix input syntax and `flake.lock`, and its inputs enter as `any`.
Existing configurations using that layout can rename their source extensions
and CLI first, then introduce `package.yax` and typed native inputs gradually.

## Editor support

Associate `*.yax` with the language ID `yax` and configure a stdio language
server with the command `["yax", "lsp"]`. The server checks unsaved buffers,
including imports open in the same editor. Formatting runs independently of
package checking and Nix evaluation. After a pause in typing, the server checks
affected documents in the background. Clients with LSP work-done progress can
show the family or evaluator, its destination, and the option paths being
inspected. For example, a Home Manager query can name the `Homes` family,
`programs.zsh.syntaxHighlighting`, and the specific `enable` option. Progress
also identifies literal predicate checks and write-type refinements.

| Editor operation | Yax support |
| --- | --- |
| Go to definition | Jump to a binding, parameter, import, type declaration, source-backed field, or method. From a contribution or a `within` clause, jump to the family declaration. Yax follows native package outputs and type re-exports when it can trace them to source. |
| References and document highlights | Find uses of a named module, family, row parameter, or local binding. Family references follow imports and selected entrypoints across the package. |
| Completion | Suggest names in scope, types, import paths, fields after `.`, and methods after `:` or `::`. For example, `[1, 2]:` offers `map` and `filter`. The receiver type determines the suggestions. |
| Code actions | Fix `{ port = 22 }` to use `:`, switch between `{ host: host }` and `{ host }`, or expand and flatten dotted attribute paths. |
| Hover and diagnostics | Inspect inferred types, module and family signatures, and Nix option patterns. Clients that prefer Markdown receive Yax code blocks for syntax highlighting. Parse and type errors appear as you edit. |

A plain Nix import opens the `.nix` file. Its value has type `any`, so the
editor needs a Yax type to suggest its fields. Builtin methods such as `map`
have types on hover and no Yax declaration to jump to.

The CLI and LSP formatters both default to 120
display columns. For 80 columns, use `yax fmt --max-width 80` and set the
server command to `["yax", "lsp", "--max-width", "80"]`. A wrapped parameter
or argument list puts each item on its own line. List literals use `[a, b]` on
one line and a trailing comma after the last item when printed vertically.
The parser accepts either spelling. A single-field attribute set prints as
`{ host: host }` when it fits. Comments inside the set and multiline field
values keep it expanded. A single token, such as a
string literal, can exceed the limit. Whitespace between tokens is optional
where the tokens can still be distinguished.

For Neovim 0.11 or later, add this to your Lua configuration after installing
the binary.

```lua
vim.filetype.add({ extension = { yax = "yax" } })
vim.lsp.config("yax", {
  cmd = { "yax", "lsp" },
  filetypes = { "yax" },
})
vim.lsp.enable("yax")
```

Neovim requests semantic tokens when the server attaches. Its colorscheme
supplies the colors for keywords, types, parameters, functions, properties,
literals, comments, and operators. This works without a Tree-sitter parser. Run
`:Inspect` on a token to see its `@lsp.type.*` highlight group.

Use `K` to inspect a type. Neovim exposes definition lookup through
`vim.lsp.buf.definition()` and code actions through `vim.lsp.buf.code_action()`.
In Insert mode, `<C-x><C-o>` requests LSP completion with Neovim’s default
LSP omnifunc. Use `:lua vim.lsp.buf.format()` to format the buffer.
[Neovim LSP documentation](https://neovim.io/doc/user/lsp/)

### Tree-sitter in Neovim

The flake exports `packages.${system}.tree-sitter-yax`, a parser with highlight
and fold queries. The parser name is `yax` and the Neovim filetype is
`yax`. In a Nixvim module with the `yax` flake input in scope:

```nix
{ config, pkgs, ... }:
{
  filetype.extension.yax = "yax";
  plugins.treesitter = {
    enable = true;
    grammarPackages = config.plugins.treesitter.package.allGrammars ++ [
      inputs.yax.packages.${pkgs.stdenv.hostPlatform.system}.tree-sitter-yax
    ];
    languageRegister.yax = "yax";
    highlight.enable = true;
  };
}
```

Open an `.yax` file and run `:InspectTree` to browse the syntax tree or
`:Inspect` to see the captures under the cursor. Lua in `extraConfigLua` and `__raw`, shell in `script` and build phases, and
Vimscript in `extraConfigVim` are highlighted using the embedded language's parser.
For an arbitrary field, write `value: /* sql */ "select 1"` or put `# sql`
on the line before the string. The corresponding Tree-sitter language must be
installed. Inside `${…}`, highlighting and hover use the Yax expression.

## Testing

```sh
cargo test --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
```

`nix flake check` also runs the Tree-sitter corpus and loads the packaged grammar
and queries in headless Neovim. For grammar development, run `tree-sitter generate`
and `tree-sitter test` in `tree-sitter-yax/` from the dev shell.

The end-to-end suite requires `nix` with flakes support and `nix-instantiate` on
your path. It launches the binary, evaluates generated files with Nix, exercises
all three flake dependency directions offline, and exchanges framed JSON-RPC
messages with a running language server.

### LSP performance

Run the editor benchmarks against an optimized server from the dev shell.

```sh
cargo build --release --locked
python3 benchmarks/lsp.py target/release/yax --json target/lsp-bench.json
```

The harness drives a real `yax lsp` process over stdio and checks the returned
edits, types, locations, tokens and diagnostics. A local stand-in for the Nix
evaluator holds an option query open while the client formats both the buffer
being checked and a second open buffer. Other cases use a 256-host document
and a package with 32 extra discoverable modules. The typing case sends eight
edits per burst and includes the diagnostics debounce in the measured latency.
CPU is total server CPU time, including startup, divided by the number of bursts.

| Operation | Budget |
| --- | ---: |
| Format during Nix evaluation | 40 ms p95, 250 ms maximum |
| Semantic tokens after an edit | 50 ms p95 |
| Cached hover | 15 ms p95 |
| Cross-file family definition after an edit | 75 ms p95 |
| Final edit to diagnostics | 650 ms p95 |
| Server CPU per eight-edit burst | 60 ms mean |
| First diagnostics with a cold option cache (small local evaluator) | 2 s |
| Same document reopened in a new server | 650 ms, zero Nix option evaluations |

GitHub Actions runs the benchmarks on pull requests and pushes to `main`.
When the pull request base contains the suite, CI builds both revisions on the
same runner and measures them with the candidate harness. A case also fails
if its median (mean for CPU) rises by more than 50% and exceeds the per-case
noise allowance in `BUDGETS`. The job summary shows the timings and the
artifact contains the raw samples. To compare two local runs, pass
`--baseline target/lsp-bench.json` when benchmarking the second binary.

`nix flake check` includes the absolute budgets. To build just that check on
Linux x86-64, run the following command. A fresh build prints the timings in
the build log.

```sh
nix build --no-link -L .#checks.x86_64-linux.lsp-performance
```