# Yax design · 7 December 2026

The **Current** examples use commit
[`248a297`](https://github.com/mbrea-c/yax/tree/248a297). **Proposed** examples
show how to write the same intent after these changes. Optional shorthand is
labelled separately.

## Bind inventory parameters on modules

**Decision.** Bind inventory parameters on the module that consumes them. A
contribution names its destination and can use parameters already in lexical
scope. Remove the `params(...)` clause from contribution headers. The examples
below use the proposed shorter spelling `to Systems { … }` for
`contribute Systems { … }`.

| Current                                 | Proposed                                               | Effect                                                                                                                                                                |
| --------------------------------------- | ------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `contribute Systems { … }`              | `to Systems { … }`                                     | Routes settings to the same destination.                                                                                                                              |
| `contribute Homes({ pkgs, ... }) { … }` | `to Homes({ pkgs, ... }) { … }`                        | Binds the same Home Manager argument in the destination block.                                                                                                        |
| `contribute Systems params(user) { … }` | `module Login params(user: User) { to Systems { … } }` | Moves the binding onto a module selected for that user. For a contribution that currently iterates over all users, see [Every user on a host](#every-user-on-a-host). |

### A selected user

At `248a297`, the account example puts `params(user)` on the contribution.
[Current example](https://github.com/mbrea-c/yax/blob/248a297/examples/families/features/accounts.yax#L9-L11)

```yax
module Login {
  contribute Systems params(user) {
    users.users[user.login]: { isNormalUser: true },
  }
}
```

Write it this way when the selected user’s entrypoint includes `Login`. Here
`User` is the inventory row type in scope.

```yax
module Login params(user: User) {
  to Systems {
    users.users[user.login]: { isNormalUser: true },
  }
}
```

Selecting `Login` for Alice supplies Alice’s row. Its `Systems` contribution
defines `users.users.alice` on her host. Any other contribution in `Login` can
use the same row. In `to Homes({ config, ... })`, the destination supplies
`config`, so it refers to the Home Manager configuration. The option checker
validates each write where it lands.

### Single-destination shorthand

| Current                                    | Proposed nested form               | Optional shorthand             |
| ------------------------------------------ | ---------------------------------- | ------------------------------ |
| `module Editor { contribute Homes { … } }` | `module Editor { to Homes { … } }` | `module Editor to Homes { … }` |

The shorthand expands to the proposed nested form when the entire module body is
one contribution. Use the nested form when the module has its own settings or
routes to several destinations.

Each binding stays beside its source, even when the module needs all three.

```yax
module Editor({ profilePrefix, ... })
  params(user: User)
  to Homes({ pkgs, ... }) {
    home.packages: [
      pkgs.neovim,
      tools.packages.${pkgs.stdenv.hostPlatform.system}.default,
    ],
    home.sessionVariables.EDITOR_PROFILE: profilePrefix + user.login,
  }
```

`Editor({ profilePrefix, ... })` binds a string supplied by the enclosing
module’s evaluator. `params(user: User)` binds the selected inventory row.
`Homes({ pkgs, ... })` binds the package set supplied by Home Manager for this
destination. All three names are in scope in the body. The fourth name, `tools`,
comes directly from the package’s declared inputs. The nested and shorthand
forms are checked against the same home options.

### Every user on a host

The current syntax also expresses iteration. A shared host module can write
`contribute Systems params(user) { logins: [user.login], }`. The runtime expands
the host’s user rows for that contribution. Moving `params` onto the shared host
module would change when its other settings apply.
[Existing fixture](https://github.com/mbrea-c/yax/blob/248a297/tests/fixtures/row-parameters.yax#L25-L42)
·
[Runtime expansion](https://github.com/mbrea-c/yax/blob/248a297/src/check/config/rows.nix#L125-L133)

Extract the per-user work into its own module. The following declaration selects
it for every row in `host.users`.

```yax
module CollectLogin params(user: User) {
  to Systems { logins: [user.login], }
}

# Inside the module that declares the inventory and the Systems family
param(user: User)
  requires { host }
  from host.users
  entrypoint CollectLogin;
```

If the inventory already uses `entrypoint user.entrypoint`, include
`CollectLogin` in each user profile that should contribute a login. Keep shared
host settings at host scope. A host with two selected users gets two login
contributions. A host with zero users still receives its shared settings.

### Compiler behavior

- Report an error at `params` in a contribution header. The diagnostic should
  point authors to a module header and remind them to select that module for the
  intended rows.
- Check a parameterized module against the row available where it is selected.
  Flag a reference to `user` if the enclosing scope supplies no such binding.
- Treat `param(user: User) ... from ...` as the inventory declaration,
  `module Login params(user: User)` as the binding, and `to Systems { ... }` as
  routing. A family’s `requires { host }` still determines which rows identify
  its destinations.

## Namespaces and module composition

| Current                              | Proposed                            |
| ------------------------------------ | ----------------------------------- |
| `mod editor;`                        | `namespace editor;`                 |
| `pub mod editor;`                    | `pub namespace editor;`             |
| `pub recursive mod features;`        | `pub recursive namespace features;` |
| `import modules [A, B];`             | `include [A, B];`                   |
| `import modules from pkg::features;` | `include from pkg::features;`       |

Use `namespace` for a branch of package names and `module` for a Nix
configuration module. For example, `pub namespace editor;` publishes the names
declared in `editor.yax`. Use `pub recursive namespace features;` to publish
declarations throughout the corresponding directory tree.

Inside a configuration module, `include` composes modules into the current
evaluation. The two forms express how to select them.

```yax
pub module Workstation {
  include [pkg::editor::Defaults, pkg::shell::Aliases];
  include from pkg::features::desktop;
}
```

The list includes exactly the named modules. `include from` recursively includes
public configuration modules in the named namespace and its descendants. The
same form works across packages, as in `include from input::policy::features;`.
Use `import type { Settings } from pkg::editor;` to bring a type into scope and
`import ./settings.nix` to load a file’s value.

## Package input bindings

| Current convention                                                                                                          | Proposed                                                                                                                                                                                           |
| --------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The evaluator forwards `specialArgs: { inputs: inputs }` and the module binds `({ inputs, ... })`. It reads `inputs.tools`. | Declare `inputs.tools` in the owning package’s manifest and read `tools` directly in the module. Omit the forwarding and the argument binding when their sole purpose was to carry package inputs. |
| If a local variable is named `tools`, read the dependency through the caller-supplied `inputs.tools`.                       | Write `input::tools` to select the owning package’s dependency explicitly.                                                                                                                         |

This extends `input::` to package output values. Existing namespace paths such
as `input::policy::features` still identify published declarations.
[Current forwarding example](https://github.com/mbrea-c/yax/blob/248a297/examples/families/package.yax)

Each direct input declared in `package.yax` introduces its alias in the
package’s outermost lexical scope. Any Yax file in that package can use the bare
name to access the resolved dependency’s outputs. For example, an editor package
that declares `inputs.tools` can use `tools` directly.

```yax
module Editor to Homes({ pkgs, ... }) {
  home.packages: [
    pkgs.neovim,
    tools.packages.${pkgs.stdenv.hostPlatform.system}.default,
  ],
}
```

The editor package chooses the `tools` dependency. Home Manager supplies `pkgs`
for this particular home, including its target platform and overlays.

**Name lookup.** Ordinary lexical shadowing applies. If a parameter or a local
binding is named `tools`, the bare name refers to that nearer binding. Use
`input::tools` to reach the package input explicitly. Only direct dependencies
introduce package names. The toolchain supplies `std` as an implicit direct
dependency. If an application and its `editor` dependency both declare `tools`,
references inside `editor` resolve using `editor`’s own bindings, regardless of
who imports its modules.

**Overrides.** Change an input through the package dependency graph. For
example, an application can set `inputs.editor.inputs.tools.follows: "tools"` in
its manifest to bind the editor’s dependency to the application’s own `tools`.
The checker and generated Nix must use the same resolved binding. Passing a
module argument named `tools` cannot replace `input::tools`.
[Package override rules](https://github.com/mbrea-c/yax/blob/248a297/README.md#resolution-and-locking)

**Flake export.** An exported Nix module captures its package’s resolved inputs
in a closure. A Nix consumer can write
`imports = [ inputs.editor.homeManagerModules.default ];` for a package that
exports a default Home Manager module. The consumer supplies its normal Home
Manager evaluation arguments and can use the module without forwarding the
editor’s dependencies through `specialArgs` or `extraSpecialArgs`.

## Family declarations

| Current family syntax                 | Proposed family syntax                    |
| ------------------------------------- | ----------------------------------------- |
| `family Homes within Systems`         | `family Homes in Systems`                 |
| `requires { user }`                   | `requires { user }` in the header         |
| `when user.manageHome`                | `when: user.manageHome,` in the body      |
| `at "home-manager".users[user.login]` | `path: "home-manager".users[user.login],` |
| `using args => …`                     | `evaluate: args => …,`                    |
| `entrypoint HomeDefaults`             | `entrypoint: HomeDefaults,`               |

**Current.** The family declaration ends with a semicolon after the last clause.

```yax
family Homes within Systems
  requires { user }
  when user.manageHome
  at "home-manager".users[user.login];
```

**Proposed.** Put the parent family and required inventory parameters in the
header. Use an attrset for the destination path, creation condition, evaluator,
and family entrypoint. In the following example, `host` and `user` are declared
inventory parameters, and each user belongs to a host.

```yax
family Systems requires { host } {
  path: systems[host.hostName],
  evaluate: args => nixpkgs.lib.nixosSystem({
    system: "x86_64-linux",
    modules: args.modules,
  }),
}

family Homes in Systems requires { user } {
  when: user.manageHome,
  path: "home-manager".users[user.login],
}
```

`in Systems` makes each home a child of its host’s system. Its `path` is
relative to that system. The `requires` clause identifies the rows that
determine each instance. Authors can use the inventory binding directly in
`when` and `path`. The `entrypoint:` field belongs to a family declaration.
Inventory declarations keep the existing `param(…) … from … entrypoint …;` form
shown above.

**`when` controls whether an instance exists.** With `manageHome: false`, a
guest can get a NixOS account from a `to Systems` block while the assembler
skips the `home-manager.users.guest` entry altogether. With `manageHome: true`,
the assembler creates the home and applies contributions routed to it. Omitting
`when` creates an instance for every eligible row.

**`entrypoint` selects a module for an instance.** A family can set
`entrypoint: HomeDefaults,` to apply that module to each instance it creates. A
family can also receive shared contributions with no entrypoint of its own. In
the example above, only `when` determines which eligible users get homes.
[Current family example](https://github.com/mbrea-c/yax/blob/248a297/examples/families/fleet.yax)
·
[Assembler](https://github.com/mbrea-c/yax/blob/248a297/src/check/config/rows.nix#L108-L151)

## Types, patterns, and method calls

| Current annotation | Proposed annotation |
| ------------------ | ------------------- |
| `Bool`             | `bool`              |
| `Int`              | `int`               |
| `Float`            | `float`             |
| `String`           | `str`               |
| `Path`             | `path`              |
| `Dyn`              | `any`               |

Named types keep PascalCase, including library types such as `List<str>` and
user-defined types such as `User`. For example, today’s `List<Dyn>` becomes
`List<any>` and can contain both integers and strings. An interface type such as
`dyn Backend` still requires the value to satisfy `Backend`.

Use qualified enum variants in match arms, for example
`DeployTarget::Local => "localhost"`. Method selection also keeps its explicit
spelling. For a receiver with both a function field and a method named `run`,
`a.run(x)` calls the field and `a:run(x)` binds the method to `a`.

## Standard library and prelude

Ship one `std` package with the Yax toolchain. It is an implicit input for every
package and for standalone Yax files. The Nix evaluator manages storage for
lists, strings, and attrsets, so one public library covers the use cases Rust
splits across `core`, `alloc`, and `std`. Compiled flake exports carry the Nix
code they use.

**The prelude determines which names are in scope.** Every file implicitly
imports the small set of names re-exported by `std::prelude`, including `List`
and `Attrs`. Use explicit imports for the rest of the library, including option
types such as `Lines` and `OptionPolicy`. A receiver’s inherent methods are
available through method lookup. For example, `xs:map(f)` needs no import and
introduces no standalone name `map`.

**New declaration in the toolchain library.** Today `xs:map(f)` gets its
implementation from a Rust table. Authors of the proposed library can supply it
in Yax as a method in `impl<T> List<T> { … }`. The call remains `xs:map(f)`. The
compiler grants permission to implement built-in types by checking the toolchain
package’s identity and rejects duplicate methods. Other packages follow the
usual ownership rule, including packages that declare their own namespace named
`std`. The Yax implementation of `map` can call `builtins.map`.

At `248a297`, the compiler keeps collection methods in a Rust table and
constructs `Module<C>` in Rust with the internal identity `std::Module`. Moving
these declarations into the shipped package gives users and editor tools Yax
source to navigate. Nixpkgs `lib` remains available for Nixpkgs-specific
operations such as the system evaluator in the family example above. Ordinary
Yax library code can run with the Nix evaluator alone.
[Collection methods](https://github.com/mbrea-c/yax/blob/248a297/src/check/collections.rs#L82-L139)
·
[Module interface](https://github.com/mbrea-c/yax/blob/248a297/src/check.rs#L1427-L1454)

## Option policies as ordinary Yax values

Make `OptionPolicy<Write, Read>` a public Yax interface. `Write` is the type a
module may assign to the option. `Read` is the type a consumer sees through
`config` after merging and applying the option. The policy supplies the merge
and apply behavior, so two policies with the same type arguments can still
handle duplicate definitions differently.

In the current checker, `Opt::new(Str {})` triggers a lookup by constructor
name. Under this proposal, `str` is the primitive string type, `Str` is a
zero-field standard-library struct implementing `OptionPolicy<str, str>`, and
`Str {}` constructs a value of that struct. A policy can also come from a
variable or an imported package.
[Current checker](https://github.com/mbrea-c/yax/blob/248a297/src/check/config.rs#L24-L92)

| Policy value     | Write       | Read  | Behavior                                                                   |
| ---------------- | ----------- | ----- | -------------------------------------------------------------------------- |
| `Str {}`         | `str`       | `str` | Surviving definitions at the same priority must agree.                     |
| `Lines {}`       | `str`       | `str` | Join string definitions with a newline.                                    |
| `JoinedLines {}` | `List<str>` | `str` | Concatenate the contributed lists, then join their elements with newlines. |

### Declaring an option

| Current                                                                                         | Proposed                                                                         |
| ----------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| `editor.name: Opt::new(Str {})`                                                                 | `editor.name: Str {}` (shorthand for `editor.name: Opt { policy: Str {} }`)      |
| `editor.name: lib.mkOption({ type: lib.types.str, default: "vi", description: "Editor name" })` | `editor.name: Opt { policy: Str {}, default: "vi", description: "Editor name" }` |

Today the checker recognizes the built-in policy names directly. The proposed
forms use ordinary structs imported from `input::std::options`. The second row
shows the native Yax spelling for an option currently expressible through
Nixpkgs.

Inside `options`, a bare policy expression `p` is shorthand for
`Opt { policy: p }`. Use the explicit `Opt` declaration to attach a default, a
description, or both to that option path. Other options can reuse the policy
with their own metadata.

```yax
import type { Opt, Str, JoinedLines } from input::std::options;

module EditorOptions {
  options: {
    editor.name: Str {},
    editor.initLua: Opt {
      policy: JoinedLines {},
      default: ["vim.opt.number = true"],
      description: "Lua to run when Neovim starts.",
    },
  },
}
```

The checker uses the policy’s `Write` type for both the declaration’s default
and assignments from other modules. For `editor.initLua`, either can supply a
`List<str>`. A bare string in either position is a type error. Reading
`config.editor.initLua` yields the policy’s `Read` type, `str`.

### Compiling and evaluating policies

Compile the check, merge, and apply behavior of standard policies to plain Nix.
For example, these are the check and merge functions for `Lines {}`. They can
run with no Nixpkgs input or `lib` argument.

```nix
{
  check = builtins.isString;
  merge = _path: defs:
    builtins.concatStringsSep "\n" (builtins.map (d: d.value) defs);
}
```

For NixOS or Home Manager, the module backend emits the complete option
declaration and type metadata, including how compatible declarations of the same
option combine. The module evaluator handles conditional definitions,
priorities, and ordering before passing the surviving definitions to the policy.
The backend can emit the declaration as an attrset directly. The precise Yax
method signatures for supplying policy behavior are still open.
[Nixpkgs option declarations](https://github.com/NixOS/nixpkgs/blob/master/lib/options.nix)
·
[Module evaluation](https://github.com/NixOS/nixpkgs/blob/master/lib/modules.nix)

**Acceptance test.** A separate package defines `Paragraphs` as a struct
implementing `OptionPolicy<str, str>` and exports it. Given two ordered
definitions `"one"` and `"two"`, its merge produces `"one\n\ntwo"` in plain Nix.
Importing that policy for a Home Manager option must produce the same string
through the generic module backend. Both cases use the public interface with no
compiler change for `Paragraphs`.
