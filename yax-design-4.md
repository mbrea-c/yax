# Yax modules · 4 December 2026

## Static module declarations and import trees

Every Yax module declaration has a name in the type system, just like a struct,
enum, or interface. The root establishes the argument interface for its import
tree. An imported module can inherit that interface or declare a smaller
contract it can work with. A root can discover a whole directory, so a leaf can
declare an option and a sibling can set it without either file naming the other.

This is a language proposal. The first example uses Yax modules directly with
NixOS and Home Manager. The later flake-parts example shows how the same design
accommodates Den.

### A feature, a machine, and a user

In `features/editor.yax`, keep the system and user parts of the editor together.
Each part is a named module with its own package path. The package indexes these
public names so other files can refer to them.

```yax
pub module pkg::editor::System({ pkgs, ... }) {
  environment.systemPackages: [pkgs.ripgrep],
}

pub module pkg::editor::Home {
  programs.neovim: {
    enable: true,
    defaultEditor: true,
    vimAlias: true,
  },
}
```

In `machines/laptop.yax`, select the system tools for the laptop and Neovim for
Alice. The inline `module { ... }` is anonymous. The `nixos` option supplies its
expected argument interface. The Home Manager option accepts the named module
`pkg::editor::Home` as a value.

```yax
pub module pkg::machines::Laptop {
  machines.laptop.nixos: module {
    import modules [pkg::editor::System];

    networking.hostName: "laptop",
    "home-manager".users.alice: pkg::editor::Home,
  },
}
```

In `root.yax`, discover only the machine declarations. The editor modules enter
the evaluation where the laptop selects them.

```yax
import type { ProjectArgs } from pkg::contracts;

pub module Configuration({ ... }: ProjectArgs) {
  import modules [pkg::schema::Machines];
  discover modules from ./machines;
}
```

`Machines` is a project library module. It declares `machines` as an attribute
set keyed by machine name and declares each entry’s `nixos` field as a submodule
with the pinned NixOS and Home Manager modules. `ProjectArgs` is the root’s
argument contract. The project chooses these names. Home Manager itself declares
`users` as an attribute set of per-user submodules.
[Home Manager’s declaration](https://github.com/nix-community/home-manager/blob/master/nixos/common.nix)

### Inline modules and recursive checking

A **module declaration** introduces a name. A **module expression** can be
anonymous. `module { ... }` binds no module arguments. Use
`module({ pkgs, ... }) { ... }` when the expression needs an argument from the
destination evaluation. The body can also capture names bound in its enclosing
lexical scope.

| Where a module appears                              | How Yax checks it                                                                                                                                                                                                    |
| --------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| An `import modules` statement                       | Check against the importing evaluation’s arguments and combine the imported option declarations and requirements there.                                                                                              |
| A submodule option                                  | Use the option’s argument interface and schema. Recursively check contributions to the same instance. For `machines.laptop.nixos."home-manager".users.alice`, both the machine and user keys identify that instance. |
| A deferred module option, such as a Den class field | Check the body against known declarations and retain the option requirements it still needs. Check those requirements when a concrete destination selects the module.                                                |

For example, suppose one file declares a custom option in Alice’s home on the
laptop and another sets it there. The checker sees both contributions in Alice’s
option tree. Moving the declaration to Bob’s home leaves Alice’s write without a
declaration. Yax should report the write and its full destination path. A dotted
assignment that crosses a submodule boundary uses the nested option schema for
the path. Names in the expression on the right still follow ordinary lexical
scope.
[Nixpkgs submodule and deferred-module types](https://github.com/NixOS/nixpkgs/blob/master/lib/types.nix)

An optional selection library could produce the imports for each machine or
user. Direct imports already give the checker a concrete set of contributions.
If arbitrary Nix decides which deferred modules to include, checking a specific
target requires its resolved selection and typed contracts for the participating
Nix modules.

### A Nixvim plugin module

In a Nixvim evaluation, a plugin configuration can use the same config-only
shorthand. This one enables Gitsigns and maps a normal-mode key to preview the
current hunk.

```yax
pub module pkg::plugins::GitSigns {
  plugins.gitsigns.enable: true,
  keymaps: [{
    mode: "n",
    key: "<leader>hp",
    action: "<cmd>Gitsigns preview_hunk<CR>",
    options: { desc: "Preview Git hunk", silent: true },
  }],
}
```

A typed Nixvim binding lets Yax reject a string assigned to the boolean
`plugins.gitsigns.enable`. Checking arbitrary fields inside an open Lua settings
table would require a more precise plugin contract.
[Nixvim Gitsigns options](https://nix-community.github.io/nixvim/plugins/gitsigns/index.html)
· [Nixvim keymaps](https://nix-community.github.io/nixvim/keymaps/index.html)

### Den interoperability at the flake-parts root

In a project using Den, `root.yax` declares `ProjectRoot`, which imports Den and
the project tree. The root names the project-defined `ProjectFlakeArgs`
interface once. Its parameter pattern binds the one argument the root itself
reads.

```yax
import type { ProjectFlakeArgs } from pkg::contracts::flake;

pub module ProjectRoot({ inputs, ... }: ProjectFlakeArgs) {
  import modules [inputs.den.flakeModule];
  discover modules from ./modules;
}
```

`modules/shell.yax` declares a project option and registers a Den aspect. The
option belongs to the outer flake-parts configuration. The Home Manager setting
belongs to the aspect’s deferred home module.

```yax
pub module pkg::project::Shell {
  options: {
    shell.banner: Opt::new(Lines {}),
  },
  config: {
    den.aspects.shell.homeManager.programs.bash.enable: true,
  },
}
```

### Config-only module shorthand

`modules/defaults.yax` only sets options, so it can put those settings directly
in the module body. It supplies a banner, exposes the finished banner as a flake
output, and includes the shell aspect by default.

```yax
pub module pkg::project::Defaults({ config, den, ... }) {
  shell.banner: "Development shell",
  flake.shellBanner: config.shell.banner,
  den.default.includes: [den.aspects.shell],
}
```

These three fields are shorthand for a single `config: { ... }` block containing
the same definitions. In `flake.shellBanner: config.shell.banner`, the left side
defines a flake output and the right side reads the merged banner through the
`config` argument in the header. Both spellings produce the same option checks
and Nix definitions.

When a module declares `options:`, place its settings under an explicit
`config:`, as in `project::Shell`. Mixing bare settings with either an
`options:` or a `config:` block is an error. The `import modules` and
`discover modules` statements can accompany either spelling because they select
modules independently of option definitions.

`den.default.includes` is an option path. The expression `den.aspects.shell`
reads the **module argument** named `den`. Den wires that argument to the
composed value of `config.den` through `_module.args.den = config.den`. This is
how the expression can see the aspect registered in the other file.
[Den’s module source](https://github.com/denful/den/blob/34a03556065c7b37b5547a8c28b4e52e72c6b6e1/nix/nixModule/default.nix)

### Module names and visibility

`module` introduces a declaration in the same namespace as `struct`, `enum`, and
`interface`. Ordinary name resolution, duplicate-name checks, and visibility
rules apply. For example, declaring both a struct and a module named `Shell` in
`project` is a duplicate declaration. A module named `Shell` in another
namespace has its own identity. Omitting `pub` gives the module the same default
visibility as a struct at that declaration site.

The Den example’s root could import the two leaves explicitly in place of its
discovery statement.

```yax
import modules [pkg::project::Shell, pkg::project::Defaults];
```

`pkg::project::Shell` resolves to the declaration in `modules/shell.yax`. Moving
the file within the discovery tree preserves its explicitly declared name. A
consumer with this package bound to the input `policy` can resolve the public
declaration as `input::policy::project::Shell`. Both explicit imports and
discovery respect visibility at the import site.

`Shell` and `Defaults` are distinct module declarations. The Den aspect key
`den.aspects.shell` is chosen in the body of `Shell` and has its own meaning in
the evaluated configuration.

### Where argument names and types come from

Yax defines a base `Module` interface for arguments common to all modules. It
declares `config` once. Its type parameter lets each evaluation supply its own
readable option tree. Every module argument interface extends `Module` directly
or through another interface.

```yax
# In Yax's standard library (excerpt)
pub interface Module<C> {
  config: C,
}

# In the project's pkg::contracts::flake
pub interface ProjectFlakeArgs extends Module<ProjectConfig> {
  inputs: ProjectInputs,
  den: ProjectDen,
}
```

In the example, `ProjectConfig` denotes the composed flake-parts configuration
type, `ProjectInputs` describes the project’s flake inputs, and `ProjectDen` is
the type of `ProjectConfig.den`.

| Argument | Type in this project                                       | Who supplies it         |
| -------- | ---------------------------------------------------------- | ----------------------- |
| `inputs` | The project’s flake inputs, including the pinned Den input | The caller of `mkFlake` |
| `config` | The readable option tree of this flake-parts evaluation    | The Nix module system   |
| `den`    | The type of `config.den` in that same evaluation           | Den’s imported module   |

The argument interface answers **“may this module request this name?”** A header
requesting `inptus` fails against `ProjectFlakeArgs`. For an unannotated leaf,
the checker can report the typo as soon as its importing context is known. The
ellipsis allows extra arguments. Only the names bound in the pattern enter
lexical scope.

The root answers **“who supplies each requested argument?”** Sources include the
evaluation’s built-ins, caller-supplied `specialArgs`, and `_module.args`
contributed by imported modules. The compiler preserves the requested names in
the generated Nix function, such as `{ config, den, ... }:`. Home Manager’s
`extraSpecialArgs` belong to its own evaluation. Setting one there does not make
it available to this outer file.
[Flake-parts module arguments](https://flake.parts/module-arguments) ·
[Home Manager integration](https://github.com/nix-community/home-manager/blob/master/nixos/common.nix)

### Argument contracts at an import

For each import, the checker asks whether **every argument record allowed by the
parent would satisfy the child**. Written as a subtype relation on records, the
rule is `ParentArgs <: ChildArgs`. For example, `ProjectRoot` can import a
module written for `Module<ProjectConfig>` because `ProjectFlakeArgs` already
guarantees `config: ProjectConfig`. A module that also requires `site: String`
cannot be imported under this root because the root’s interface has no `site`
field. This is contravariance in the module’s argument type. Structurally
compatible interfaces can have different names.

| Imported module header                                  | Argument contract and bindings                                                                                                          |
| ------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| `module Defaults({ config, den, ... })`                 | Inherits the importing module’s interface. Binds `config` and `den` with their types from that interface.                               |
| `module Shell`                                          | Shorthand for `module Shell({ ... })`. Inherits the interface and binds no named arguments. The body can still set and declare options. |
| `module Report({ config, ... }: Module<ProjectConfig>)` | Declares its own reusable contract. Its body and its imports can rely on what that contract guarantees.                                 |

The rule applies at every edge. `ProjectRoot` binds only `inputs`, yet its
interface also guarantees `den`, so its child `Defaults` can bind `den`.
Conversely, if `Report` explicitly exposes only the base contract, a child of
`Report` cannot require `den` through that edge. This keeps `Report` usable
under any root that satisfies its declared contract. An unannotated module
reached from two different roots must check in both contexts to be usable in
both.

### Import and discovery rules

- **Explicit and discovered imports use the same argument check.** A missing
  required field or an incompatible field type is an error at the import. For
  discovery, the diagnostic also identifies the discovered module.
- **`import modules [a, b];`** adds module values to the enclosing evaluation.
  It is a direct statement in a module block and lowers to Nix’s `imports`. A
  leaf can omit it. Ordinary `import type` continues to introduce names for use
  in source code.
- **`discover modules from ./modules;`** recursively finds visible, named module
  declarations in `.yax` files under the directory. A file containing only
  helper declarations contributes no module. Adding or removing a visible module
  changes the root’s import list on the next check. The compiler uses the same
  expansion for type-checking and Nix emission.
- **The root’s transitive imports determine membership.** Directory names
  organize files. A sibling relationship, a `mod` namespace, or a type import
  does not by itself add a file to an evaluation. No additional composition
  declaration is needed.
- **Discovery of plain `.nix` modules is opt-in.** A mixed tree needs an
  explicit file-selection convention. A foreign module also needs a typed
  signature before Yax can certify the arguments and options it contributes. The
  syntax for mixed-tree discovery is open.

Import selection has to finish before the module system can use `_module.args`.
The root above can import `inputs.den.flakeModule` because its caller supplies
`inputs` during import resolution. It could not use the resulting
`_module.args.den` to decide whether to load Den. Arbitrary Nix that chooses
imports may require evaluation for the particular root being checked.
[Nixpkgs module system](https://github.com/NixOS/nixpkgs/blob/master/doc/module-system/module-system.chapter.md)

### Checking distributed options

Each module signature records the options it declares, the paths it writes and
the types of those contributions, and the paths it reads with the types its
expressions require. At the root, the checker combines declarations across the
import graph and checks every requirement. While editing a leaf in isolation,
the checker can record an unresolved option requirement. Selecting a root
determines whether that requirement is satisfied.

An option declaration specifies the type accepted from each definition, the type
produced by merging surviving definitions, and the type exposed through `config`
after `apply`. In this example `Lines {}` is a proposed merge-policy struct.
Each definition contributes a `String`, multiple contributions join with
newlines, and `config.shell.banner` reads as a `String`. A policy that accepts
lists of strings and joins the merged list in `apply` would instead accept
`List<String>` on writes and expose `String` on reads. Compatible value types
alone do not establish that two declarations specify compatible merge behavior.

| Change to the example                                                                                        | Expected result                                                                                     |
| ------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------- |
| Request `dne` in the header of `defaults.yax`                                                                | Under `ProjectRoot`, the checker flags `dne` in the leaf and suggests the inherited argument `den`. |
| Give discovered `Shell` a separately declared interface with the same fields and types as `ProjectFlakeArgs` | The import passes the structural argument check.                                                    |
| Import a leaf annotated with `Module<ProjectConfig>`                                                         | The import passes because `ProjectFlakeArgs` provides the required `config`.                        |
| Discover a leaf whose contract also requires `site: String`                                                  | Error at discovery, naming the leaf and the missing `site` argument.                                |
| Drop Den’s import while keeping both leaves                                                                  | The root cannot supply the requested `den` argument or Den’s option declarations.                   |
| Remove `shell.yax` from discovery                                                                            | The root can point from the write to `shell.banner` in `defaults.yax` to the missing declaration.   |
| Write `shell.banner: 42`                                                                                     | The write fails against the declared `String` input type.                                           |
| Add another discovered module contributing a string banner                                                   | Both writes type-check. Nix merges their values using the declared policy.                          |

### Nix interoperability

Yax emits ordinary Nix modules. Nix still computes option values lazily, handles
priorities and ordering, and runs merge and apply functions. Static checks
establish types for successful evaluation. Conflicting definitions, a throwing
merge function, or a recursive value can still make evaluation fail.

For a plain Nix dependency, its Yax binding must describe the argument and
option contracts the checker relies on. The root example assumes that
`ProjectFlakeArgs` satisfies the input contract of Den’s module and that its
binding describes how Den supplies `den` from the composed `config.den`. The
same structural argument check applies to Yax and foreign module imports.
Inspecting a list of imported filenames cannot recover the output type of an
arbitrary Nix `apply` function. The representation of those foreign signatures
and the exact `Opt` constructor API remain design work.
