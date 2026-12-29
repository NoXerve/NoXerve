# C and C++

Status: planned. None of this is built. It is a design, with its decisions taken.

Terms, boundaries, versions and owners are defined in [model.md](model.md).

A C or C++ service is a WebAssembly component like any other. It is packed as a signed `.nox` with its manifest, declares its interfaces in WIT and the law of each function in `[laws]`, and runs in its own WebAssembly VM instance with NoXerve linked in. This page says which target such a component is built for and what it waits on, how it is written and built, how its laws are kept without Rust's type system, and how an existing C or C++ program becomes one. ReGameDLL_CS, the game library of a Half-Life-family server, is the worked case. The last part names the limits of today's WebAssembly that the design meets.

Nothing here adds a mechanism to NoXerve. The packer, the host and NoXerve keep the same rules for every language ([sdk-next.md](sdk-next.md#the-interface-is-written-once)). A C service gets generated headers and a compiler that refuses what it can, and the packer and the host refuse the rest. The packer packs only a component built with NoXerve's bindings for its language.

## What the rest of the design already fixes

Most of these rules come from other documents, and several of them are still planned there. They decide most of what follows.

- **A service is entered only through its exports** (`lifecycle`, `callables` and its own functions), each a call or an event. It has no `main` loop of its own.
- **Threads are off inside a component, and components share no memory** (rules D1 and S2 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)). D1 turns threads off today. Parallelism comes from many workers, never from threads that share memory ([architecture.md](architecture.md#parallelism-on-a-node)). Cooperative threads, which switch only where one waits, are a planned narrowing of D1 ([Decided](#decided), item 7), and D1, [security.md](security.md#features-and-revocation) and [platform.md](platform.md) change when they land.
- **A program at the edge** makes the outermost call, as a client of the service ([model.md](model.md#one-meaning-per-word)). It states the call's deadline and carries in anything that depends on where and when it runs (as [sdk-next.md](sdk-next.md) keeps it for every program).
- **Services read no clock** (planned). The packer is to refuse a component that imports `wasi:clocks`. A service that needs a time takes it as an argument from the edge ([sdk-next.md](sdk-next.md#law-checks-at-pack-time), decision 10 there).
- **Randomness is by pedigree** (planned). The host is to link `wasi:random/insecure` to draws by the call's pedigree, and `wasi:random/random` only with `[capabilities] random = "secure"` ([sdk-next.md](sdk-next.md#the-wit-and-the-host)).
- **Files are fixed folders**, `/assets`, `/data`, `/cache`, `/tmp`, `/spaces/<name>` and the read-only `/content/<kind>/<id>` of the content packages a service accepts (planned, [content.md](content.md)), each present only when the manifest declares it ([packages.md](packages.md#storage-fixed-places-not-arbitrary-paths)). A worker opens no other path. Today `/assets`, `/data` and `/cache` are built, and `/tmp` and named spaces are planned.
- **Sockets are outbound only, to declared destinations** (planned, [security.md](security.md)). Today a service's component gets no sockets at all.
- **A service never listens on a port.** This page sets the rule ([Decided](#decided), item 9). **Enforced by** (planned): the host refuses `listen` in the sockets interface it links, with `denied`, since pack time cannot tell a component that will listen from one that will only connect (`a_service_cannot_listen`).
- **A call that waits needs level 2** (in progress). Level 2, `noxerve:platform@1.2.0`, is the asynchronous platform interface, with an async `call`, `gather`, `lifecycle.start` and callables. A synchronous export cannot wait on an async import ([sdk-next.md](sdk-next.md#many-calls-at-once-in-one-worker)).
- **Code is fixed when the package is signed.** The host checks the package before any of its code loads (rule H3, planned for NoXerve's own package and built for services'), so nothing loads code that the package does not hold.

## The toolchain, as of December 2026

| Piece | State | Source |
|---|---|---|
| wasi-sdk | wasi-sdk-35, 11 December 2026, on LLVM 23.1.6. Targets `wasm32-wasip1`, `wasm32-wasip2`, `wasm32-wasip3` and `wasm32-wasip1-threads`, with a CMake toolchain file for each. | [release](https://github.com/WebAssembly/wasi-sdk/releases/tag/wasi-sdk-35), [README](https://github.com/WebAssembly/wasi-sdk/blob/main/README.md) |
| Linking a component | For `wasm32-wasip2` and later, clang calls `wasm-component-ld`, which wasi-sdk bundles, so the linker's output is a component. No separate adapter step is needed. | [wasm-component-ld](https://github.com/bytecodealliance/wasm-component-ld) |
| WASI 0.3 | Ratified as 0.3.0 on 11 June 2026, with `async func`, `stream<T>` and `future<T>` in the component model. 0.3.3, of 8 December 2026, adds cooperative threads. | [0.3.0](https://github.com/WebAssembly/WASI/releases/tag/v0.3.0), [0.3.3](https://github.com/WebAssembly/WASI/releases/tag/v0.3.3), [announcement](https://bytecodealliance.org/articles/WASI-0.3) |
| wasmtime and WASI 0.3 | WASI 0.3.0 and component-model async are on by default since wasmtime 46 (22 June 2026). | [RELEASES.md, 46](https://github.com/bytecodealliance/wasmtime/blob/release-46.0.0/RELEASES.md) |
| wit-bindgen | 0.64.1, 11 December 2026. `wit-bindgen c` writes `<world>.h`, `<world>.c` and `<world>_component_type.o`. A C++ generator for C++17 and later exists, with coroutine async since 0.64.0, and has made no stability statement. | [C generator](https://github.com/bytecodealliance/wit-bindgen/blob/main/crates/c/README.md), [repository](https://github.com/bytecodealliance/wit-bindgen) |
| Async in C | The C generator emits async bindings for an `async func` by default. An async export returns a callback code (exit, yield or wait), and the author writes a `_callback` function that takes the next event. Subtasks, waitable sets, and stream and future reads and writes have helpers. No stability statement for C async has been made. | [generator source](https://github.com/bytecodealliance/wit-bindgen/blob/main/crates/c/src/lib.rs), [stream test](https://github.com/bytecodealliance/wit-bindgen/blob/main/tests/runtime/simple-stream/test.c) |
| Cooperative threads | wasi-sdk-35 turns cooperative threads on for `wasm32-wasip3`. In wasmtime they sit behind `component-model-threading`, described as very incomplete and off by default. | [wasi-sdk, cooperative threads on p3](https://github.com/WebAssembly/wasi-sdk/pull/675), [component model binary format](https://github.com/WebAssembly/component-model/blob/main/design/mvp/Binary.md) |
| Shared libraries | wasi-sdk builds position-independent and shared libc and libc++ for p2 and p3. `wasm-tools component link` links them into one component, and `--dl-openable` lets `dlopen` find, at run time, libraries linked in at build time. | [wit-component linking](https://github.com/bytecodealliance/wasm-tools/blob/main/crates/wit-component/src/linking.rs), [dynamic linking example](https://github.com/WebAssembly/component-model/blob/main/design/mvp/examples/SharedEverythingDynamicLinking.md) |

The WebAssembly features themselves are in [Limits of today's WebAssembly](#limits-of-todays-webassembly).

## The target

C and C++ services are built for `wasm32-wasip3` only, at API level 2 or later. There is no earlier stage on `wasm32-wasip2`. A call from C waits on level 2's async `call`, and `wasm32-wasip3` is the target whose libc, generator and threads speak the component model's async. A synchronous stage would be a second form of every C service, kept for a while and then rebuilt, and its spreads would need a workaround of their own. So C services wait for the asynchronous platform interface, and are built once it is there.

### What C services wait for

Each item is runtime or tooling work, and a C service can be built and packed once the first five are done.

1. **Level 2, released.** Its `call`, `gather`, `values` and async `lifecycle.start` are frozen in a release ([packages.md](packages.md#api-levels)). Today they are in progress, and a node links them only for a package whose `min-level` is 2 or more.
2. **WASI 0.3 in the host.** A `wasm32-wasip3` component's libc imports the 0.3 versions of `wasi:cli`, `wasi:filesystem` and `wasi:random`. Today the host links the 0.2 interfaces only. It must link the 0.3 ones a service may use, with the same rules as at 0.2. Standard output and error become log lines, files are only the declared folders, insecure randomness is drawn by pedigree, and no clock is linked.
3. **The packer, for 0.3 imports.** `cargo noxerve pack` applies its refusals to 0.3 imports exactly as to 0.2 ones. These are `clock_import` and `secure_random_undeclared`, both planned, and the refusal of undeclared sockets and the level check, which exist today.
4. **A component without clock imports.** A spike confirms that a `wasm32-wasip3` C component that calls no clock function imports no `wasi:clocks`, as decision 10 of [sdk-next.md](sdk-next.md#decided) asks for Rust.
5. **wit-bindgen's C async, pinned.** The generator has made no stability statement for C async, so its version is pinned in `noxerve.lock`. The NoXerve layer wraps its callback form, so that a change in the generator changes the layer and no service.
6. **Later, and not needed to start.** Cooperative threads complete and on by default in wasmtime, for any C or C++ service that uses threads, and streams across the platform interface, so that a program at the edge can hand a connection in to a ported program as a WASI 0.3 `stream` ([Existing C and C++ programs](#existing-c-and-c-programs)).

**Enforced by** (planned): `a_wasip3_c_component_serves_a_call`, a host test that runs a C component built with wasi-sdk for `wasm32-wasip3` and calls it; `pack_refuses_a_wasip3_clock_import`; and the spike of item 4, kept as a test that packs a C component that calls no clock function.

## New services in C and C++

### Bindings in two layers

The headers are generated from the service's WIT and its manifest, in two layers. Each layer has one owner.

| Layer | Made from | What it holds | Owner |
|---|---|---|---|
| Canonical ABI | the world's WIT | the WIT types as C types, lifting and lowering, async exports and their callbacks, the component-type object | wit-bindgen's C generator, used as a library and pinned in `noxerve.lock` |
| NoXerve | the WIT, the manifest and the API level | a view type for each law, the export prototype of each function with its view, typed stubs for calls (`by_key`, `on_all` and spreads), a handle for each declared state, hold and object, accessors for each declared storage space, and the `noxerve:bindings` section | `cargo noxerve bindings` |

`cargo noxerve bindings c` (planned) writes both layers into `target/noxerve/bindings/c/`, the place [sdk.md](sdk.md#the-layout-of-a-service-project) gives generated stubs. The author includes one header, `<service>.nx.h`, and never the raw layer. The NoXerve layer implements the raw exports that wit-bindgen declares, opens the view for the call, and calls the author's function.

wit-bindgen's generator is the base because it is the one that tracks the component model's canonical ABI, async included, and no other C binding generator for components is maintained in 2026. NoXerve adds only what comes from the manifest. A second implementation of the canonical ABI would be a second owner of it.

**C++ is templates over the C layer.** `cargo noxerve bindings cpp` (planned) writes `<service>.nx.hpp`, whose views, stubs and handles are templates that call the generated C layer. One generated layer therefore carries the laws, for both languages. Errors go through return values. Every operation of the C++ layer returns `nx::result<T>`, an expected-style type that holds a value or a `failure`, as Rust's `noxerve::Result<T>` does, and the layer never throws. The service's own WIT types come from wit-bindgen's C++ generator once that generator states its stability. Until then C++ uses the C types, through the C++ layer.

### Laws without a type system

A C or C++ service declares its laws in `[laws]` of `manifest.toml`, keyed as for every language ([packages.md](packages.md#function-laws)). For C and C++ they are declared there only, while a Rust service states them by its functions' receivers, `&self` for `read-only` and `&mut self` for `once` ([sdk.md](sdk.md#how-the-sdk-is-built)). No attribute, macro or custom section of the author's repeats them, since a second place would be a second owner of each law. The laws are those of [packages.md](packages.md#function-laws) today, `read-only`, `idempotent` and `once`, with an effect key for a keyed `once`. The C SDK is planned to follow the next Rust SDK ([sdk-next.md](sdk-next.md#functions-reads-or-changes)), whose laws are proposed and not yet built. A C function then states one of two laws, reads or changes, and a function without a law line is still refused, as a Rust function without a receiver is. Every change runs exactly once under an effect key that NoXerve derives from the call tree, and a change cut short after its claim stays unknown for its key and never runs again ([sdk-next.md](sdk-next.md#exactly-once-in-noxerve)). `idempotent` and keyed `once` stay in the manifest, for services that write them by hand. Four checks then hold the code to the laws, from the earliest to the last.

**1. The compiler, through views.** The generator reads each function's law and gives its export prototype a first parameter of that law's view type, `nx_read_only *`, `nx_idempotent *`, `nx_keyed *` or `nx_once *`. Every generated operation that needs a grade takes a view through a C11 `_Generic` selection that lists only the views of that grade and above, and sends every other view to a declaration marked unavailable, whose message names the rule. A write in a `read-only` function therefore does not compile.

```text
src/hello.c:14:5: error: 'nx_notes_put_needs_idempotent' is unavailable:
    a `read-only` function writes nothing: `put` needs an `idempotent` or `once` function
```

The grades follow `CallableFrom` of [sdk-next.md](sdk-next.md#functions-reads-or-changes). A `read-only` stub takes any view, an `idempotent` or keyed stub takes `nx_idempotent`, `nx_keyed` or `nx_once`, and an unkeyed `once` stub takes `nx_keyed` or `nx_once`. A keyed callee's stub takes an `nx_effect_key`, which only `nx_key(self, label)` makes. C++ gets the same through a grade parameter, `nx::view<nx::read_only>`, with `requires` clauses whose `static_assert` names the rule.

**2. The packer, against the bindings.** One rule holds for every language. Every component must carry the custom section that its NoXerve SDK writes, which records its laws and is what the packer checks. For C and C++ that section is `noxerve:bindings`, and for Rust it is `noxerve:laws` ([sdk.md](sdk.md#how-the-sdk-is-built)). `cargo noxerve pack` is to refuse a component that carries neither (planned), with the error `no NoXerve bindings in this component; build it with a NoXerve SDK`. For Rust, the attribute form writes `noxerve:laws` today, and the refusal applies to Rust once the next SDK's migration away from `[laws]` in `manifest.toml` is done ([sdk-next.md](sdk-next.md#order-of-work)). Until then a Rust component that declares its laws in the manifest, such as `examples/hello`, still packs. The C layer's section holds the API level, the generator's version and the digest of the `[laws]` and `[state]` tables it was generated from. For a C or C++ component, the packer compares the digest with the manifest it packs, and refuses a component whose headers were made for other laws, with the error `the bindings were generated for other laws; run cargo noxerve bindings again`. Without that check, a law weakened in the manifest after the build would keep code that the new law forbids. The packer also refuses a component that uses the exception-handling feature of WebAssembly, with the error `this component uses WebAssembly exceptions, which no API level allows; build C++ with -fno-exceptions`. The host refuses the same component when it loads, since exceptions are on no level's list of WebAssembly features ([security.md](security.md#webassembly-features)).

The WIT stays the definition of the interface, and any language binds it to call the service. Packing a component, though, needs NoXerve's generated bindings, for two reasons. The bindings have one owner, so a stub, a view or a handle means the same in every service of one language, and a fix to the layer comes to every service that is rebuilt. And the laws are always carried, since a component without the section has bindings that never saw its laws, and nothing would say that its code was compiled against the laws it is packed with.

**3. The packer, by running the component.** The law checks at pack time run every `read-only` and `idempotent` function twice, and again after other writes, in a scratch host ([sdk-next.md](sdk-next.md#law-checks-at-pack-time)). They read only the compiled component, so they hold for C exactly as for Rust.

**4. The host, at the call.** C code can declare a raw import itself and call it past the views. The host knows the law of each running call. In a call whose law is `read-only` it refuses every import that changes something, naming the function and what it tried, as a definite failure that no caller sends again, and a write to a storage space through `wasi:filesystem` with `read-only`, a write stream kept from an earlier call included (built). A callable runs under the law of the call that created it. That is the same rule as for Rust, in either form ([sdk-next.md](sdk-next.md#the-host-rule-a-call-that-reads-changes-nothing)). The rest of the grade monitor, such as an `idempotent` call that calls a `once` function, is planned ([sdk-next.md](sdk-next.md#the-wit-and-the-host)). This is the floor for C, under the views.

C has no borrow checker, so a view kept past its call is not refused by the compiler. The layer clears the view when the call returns, and a use after that traps in the layer's check. A memory error in C code breaks only the component's own sandbox (S2). The call fails, the host ends that worker's WebAssembly VM instance, and the worker makes a new one.

**Enforced by** (planned): compile-fail cases run with wasi-sdk's clang, `c_write_in_read_only`, `c_once_from_idempotent` and `c_string_for_key`, and the same in C++; the pack refusals `pack_refuses_a_component_without_bindings`, for a C component and for a Rust one, `pack_refuses_bindings_generated_for_other_laws` and `pack_refuses_a_component_that_uses_exceptions`; the language-independent pack-time law checks; and the host test `an_idempotent_call_cannot_call_once`, with a C component that calls the raw imports. The host's refusal of a change in a call that reads is built, and `a_read_only_call_cannot_write` checks it with a Rust component in the manifest form, whose code reaches the imports past any grade, as C code would; a C component is to run the same test.

### Building

The build is the language's own. NoXerve adds the bindings before it and the packer after it, and there is no second tool for C.

- **Compiler.** wasi-sdk-35 or later, target `wasm32-wasip3`. A service exports no `main`, so it is built with `-mexec-model=reactor`. Clang links the component through `wasm-component-ld`, which takes the world from the component-type object of the raw layer.
- **Libraries.** C and C++ libraries that the service needs are compiled with the same toolchain and linked statically. A library built as shared is linked into the same component with `wasm-tools component link`.
- **`cargo noxerve`.** The same binary packs Rust, C and C++. It gains `bindings c` and `bindings cpp`, and reads the component the way it does today. The build flags that `bindings cpp` prints for a C++ service include `-fno-exceptions`. It also runs without Cargo, as `cargo-noxerve noxerve …`, and once a prebuilt `cargo-noxerve` is released for each system (planned), a C project needs no Rust toolchain. One packer keeps one set of checks.
- **CMake.** The C SDK ships a CMake package, `NoXerve`, which gives `noxerve_service()`. It runs `cargo-noxerve noxerve bindings`, adds the generated sources, sets the reactor model, the forced include and `-fno-exceptions` for C++, and adds a `pack` target. It is used with wasi-sdk's own toolchain file for p3.
- **Forced include.** The layer's `nx_rules.h` is included in every file of a new service. It marks `time`, `clock_gettime`, `gettimeofday`, `clock`, `sleep`, `usleep`, `nanosleep` unavailable, with the rule in the message, so a clock is refused when the file compiles rather than when it is packed. It marks `pthread_create` unavailable too, until cooperative threads land. A ported program links the port layer instead ([Existing C and C++ programs](#existing-c-and-c-programs)).

### A minimal C service

The service keeps one note per room, in merge state, and echoes text.

`wit/hello.wit`:

```wit
package example:hello@0.1.0;

interface greet {
    echo: func(text: string) -> string;
    remember: func(room: string, note: string);
    recall: func(room: string) -> option<string>;
}

world service {
    include noxerve:platform/service-worker@1.2.0;
    export greet;
}
```

`manifest.toml`:

```toml
[service]
id = "org.example.hello-c"
name = "Hello in C"
version = "0.1.0"
world = "example:hello/service@0.1.0"
min-level = 2

[interfaces]
exports = ["example:hello/greet@0.1.0"]

[laws]
"example:hello/greet@0.1.0#echo" = "read-only"
"example:hello/greet@0.1.0#remember" = "idempotent"
"example:hello/greet@0.1.0#recall" = "read-only"

[state.notes]
kind = "keyed"
consistency = "merge"
merge = "last-writer"
value = "string"
```

The `[state.notes]` table uses the state schema of the next SDK ([sdk-next.md](sdk-next.md#state-the-type-decides)), in which `kind = "keyed"` with a consistency and a merge takes the place of today's `kind = "map"`.

`src/hello.c`:

```c
#include "hello.nx.h"

nx_result greet_echo(nx_read_only *self, nx_str text, nx_string *out) {
    (void)self;
    return nx_string_copy(out, text);
}

nx_result greet_remember(nx_idempotent *self, nx_str room, nx_str note) {
    return nx_notes_put(self, room, note);
}

nx_result greet_recall(nx_read_only *self, nx_str room, nx_option_string *out) {
    return nx_notes_get(self, room, out);
}
```

`nx_str` is a borrowed string that lives for the call, and `nx_string` an owned one that the layer hands back to the canonical ABI and frees after the return. `nx_notes_put` and `nx_notes_get` exist because the manifest declares `[state.notes]`. Without the declaration they are not generated, so the call does not compile. `start` and `stop` are optional, as `nx_start(nx_once *self)` and `nx_stop(nx_once *self)`. None of these functions waits, so each is a plain `func` in the WIT.

Built and packed (planned):

```sh
cargo-noxerve noxerve bindings c . -o target/noxerve/bindings/c
"$WASI_SDK_PATH/bin/clang" --target=wasm32-wasip3 -mexec-model=reactor -O2 \
    -include nx_rules.h -I target/noxerve/bindings/c \
    src/hello.c target/noxerve/bindings/c/*.c target/noxerve/bindings/c/*.o \
    -o target/noxerve/component.wasm
cargo-noxerve noxerve pack . -o dist
```

Or with CMake, configured with `-DCMAKE_TOOLCHAIN_FILE=$WASI_SDK_PATH/share/cmake/wasi-sdk-p3.cmake`:

```cmake
cmake_minimum_required(VERSION 3.24)
project(hello C)
find_package(NoXerve REQUIRED)
noxerve_service(hello SOURCES src/hello.c)
```

The same function in C++:

```cpp
#include "hello.nx.hpp"

nx::result<> greet::remember(nx::view<nx::idempotent> self, std::string_view room, std::string_view note) {
    return self.notes().put(room, note);
}
```

### Calls, spreads and async

A function that calls another worker is an `async func` in its WIT, because it waits on level 2's async `call`. Its C export, as wit-bindgen's C generator emits it, returns a callback code and takes each event in its `_callback` function. The NoXerve layer starts each call through a generated stub, wraps the pending call in a handle that the event names, and keeps the function's own data in a frame that it frees when the function returns. While the function waits, the worker runs its other calls in the same loop ([sdk-next.md](sdk-next.md#many-calls-at-once-in-one-worker)).

A spread is several calls started from one function, which NoXerve runs at once on many workers through level 2's `gather`. The callback takes each answer as it comes, and the C layer folds them with the combiner of the result type, chosen from the generated stub. C cancels a call or a spread explicitly with `nx_cancel`, and a satisfied spread cancels the rest.

C++ awaits the same calls with coroutines that the C++ layer's templates give over the C layer's callback form, so a call reads `co_await self.hits(c).by_key(c)`, and cancelling is the coroutine's destruction. Once wit-bindgen's C++ generator states its stability, the service's own types come from it, and the coroutines stay the C++ layer's.

### C++ specifics

- **No exceptions.** C++ services are built with `-fno-exceptions`, and the libc++ they link is wasi-sdk's default one, built without them. wasmtime supports WebAssembly exceptions only with its garbage collector built in, and that would add a collector to the engine every node trusts, so no API level allows the feature. Errors go through return values, `nx::result<T>` in the C++ layer and `nx_result` in C, and a `failure` crosses an export as the WIT's own error. An `operator new` that fails traps the call instead of throwing `std::bad_alloc`, so code that must survive a failed allocation uses `new (std::nothrow)` and checks the pointer.
- **RTTI** works with the defaults.
- **Static constructors** run when the worker's WebAssembly VM instance starts, before `start`. They read no state and make no call, since no call is running yet, and the layer refuses a platform import outside a call.
- **Coroutines** need no exceptions. A coroutine's `unhandled_exception` is never reached, since nothing throws.
- **`std::thread`** does not compile under `nx_rules.h` until cooperative threads land, and `std::chrono::system_clock` and `steady_clock` are refused with the clocks.
- **`std::random_device`** reads `wasi:random/random`, so it needs `random = "secure"`. `std::mt19937` seeded from `nx_seeded()` gives the same draws on every worker.

## Existing C and C++ programs

An existing program becomes a service in three moves. It is built with wasi-sdk for `wasm32-wasip3`, it is linked with the port layer, which maps the POSIX calls that WASI lacks onto what NoXerve allows, and its entry points become the exports of a WIT world with laws. The port layer is planned. Its library is `libnx-port`, and it is part of the C SDK.

### What WASI 0.2 and 0.3 cover

| POSIX area | WASI 0.2 | WASI 0.3 | wasi-libc |
|---|---|---|---|
| files and directories | `wasi:filesystem`, preopened directories | the same, with async functions | `open`, `read`, `stat`, `opendir`, a current directory emulated over the preopens |
| standard streams, arguments, environment | `wasi:cli` | the same | `stdin`, `stdout`, `stderr`, `argv`, `environ` |
| clocks | `wasi:clocks` | the same | `clock_gettime`, `time`, and `clock` and `times` with `_WASI_EMULATED_PROCESS_CLOCKS` |
| randomness | `wasi:random` | the same | `getentropy`, `arc4random` |
| TCP, UDP and name lookup | `wasi:sockets`, with a `network` resource | `wasi:sockets` with async `connect`, `listen`, `accept`, `send` and `receive`, granted by the world's imports | BSD sockets on p2 and p3 |
| threads | none | cooperative threads, from 0.3.3 | `pthread_*` on every target, with spawning only on `wasm32-wasip1-threads`, which wasmtime no longer runs, and cooperatively on p3 |
| `mmap` | none | none | `_WASI_EMULATED_MMAN`, memory from `malloc` with file contents read in, and `MAP_FIXED` refused |
| signals | none | none | `_WASI_EMULATED_SIGNAL`, `signal` and `raise` within the program |
| processes | none | none | `getpid` with `_WASI_EMULATED_GETPID`, and no `fork`, `exec` or `wait` |
| dynamic loading | none | none | `dlopen` and `dlsym` over libraries linked into the component at build time |
| `setjmp`, `longjmp` | none | none | `-mllvm -wasm-enable-sjlj -lsetjmp`, on wasm exception handling |

The sources are the [wasi-sdk README](https://github.com/WebAssembly/wasi-sdk/blob/main/README.md), [SetjmpLongjmp.md](https://github.com/WebAssembly/wasi-sdk/blob/main/SetjmpLongjmp.md), the headers of [wasi-libc](https://github.com/WebAssembly/wasi-libc), and the [WASI releases](https://github.com/WebAssembly/WASI/releases).

### The port layer, area by area

| Area | What the port layer does | Refused by design, and why |
|---|---|---|
| `main` and the event loop | `lifecycle.start` runs the program's initialization. Until cooperative threads run, the program is split into initialization and handlers, each an export. Once they run, `main` may run as a cooperative thread that the start export begins, whose blocking `read`, `accept` and `poll` park it until a call or a stream arrives. | A `main` that runs without ever waiting holds the worker, since nothing preempts it. |
| files | The program's tree is packed into `/assets` and the current directory set there. The paths it writes are mapped at build time onto `/data` or `/cache`, by a table in the port's build. `/proc` and `/dev` reads return what the table gives, or `ENOENT`. | Any other path, because a service never names a path on the node, and hard links, because a space counts each file once. |
| memory and `mmap` | `malloc` up to `[limits] memory-mb`, and `NULL` past it, with a ceiling of 4 GiB ([Limits](#limits-of-todays-webassembly)). `mmap` of private and anonymous memory, as wasi-libc emulates it. | `MAP_SHARED`, `shm_open` and `MAP_FIXED`, because workers share no memory (S2), and `mprotect`, which linear memory has no means for. |
| threads | Cooperative threads, once wasmtime's support is complete and on by default. `pthread_create` then makes a cooperative thread, and threads switch only where one waits, on a contended mutex, a condition variable, a call, a stream, or `sched_yield`. The switch points are fixed by the program and the results of its imports, so every run under one seed gives the same trace. Until then `pthread_create` fails with `EAGAIN`, as D1 turns threads off today. | Threads that run in parallel, because D1 turns threads off, and cooperative threads are its only planned narrowing. A pool of threads for parallel work gets no speedup, and that work is spread across workers with a spread instead. A thread that spins on a flag another thread sets never sees it change. |
| sockets | Outbound `connect` to the destinations in `[capabilities].network` (planned). A program that serves a protocol gets its connections from a program at the edge, which owns the port and hands each connection in as a stream (planned with streams across the platform interface), and `accept` returns those streams. | `bind` and `listen` on a node's port, because a service has no listening capability and a port is a fact of the deployment, never of a package. The host refuses `listen` (planned). Also raw sockets, and broadcast and multicast discovery, because workers are found by NoXerve, not by the network. |
| processes | `fork`, `vfork`, `exec*`, `system`, `popen` and `posix_spawn` fail with `ENOSYS`. A helper program is ported as a service of its own and called. | `fork`, because a new worker comes from placement, not from copying one. Running an executable on a node is the kernel `exec` interface (planned), granted only in kernel mode, and is not the port layer's. |
| signals | Handlers for `SIGTERM`, `SIGINT` and `SIGHUP` run from `lifecycle.stop`, at the point where the program waits. `raise` works within the program. | `SIGALRM` and every timer, because services read no clock. Handlers for `SIGSEGV` and `SIGFPE`, because a trap ends the worker's WebAssembly VM instance, and `kill` of another process. |
| time | The program gets no clock. Time is carried in by calls from the edge. A program that needs a time, such as a frame loop, takes it as an argument of the call that drives it, and the port's glue stores it where the program reads it. `poll` and `select` accept a wait of 0 or one without a limit, and the running call's deadline ends the second. | `clock_gettime`, `time`, `sleep` and finite timeouts, because physical time decides nothing in a service ([decisions.md](decisions.md#what-noxerve-does-not-build)). `time()` used only to seed `srand` is replaced by `nx_seeded()`. |
| randomness | `rand` is libc's own generator, and `srand(nx_seeded())` gives every worker the same draws. `wasi:random/insecure` is drawn by pedigree. | `getentropy` and `arc4random` without `random = "secure"`. |
| dynamic loading | `dlopen` and `dlsym` find the libraries linked into the component at build time with `wasm-tools component link --dl-openable`. | Loading code from a file at run time, because the host verifies all code before it loads (H3), and a plugin is either in the signed package or does not run. |
| `setjmp`, `longjmp` and C++ exceptions | Nothing. A ported program is built with `-fno-exceptions`, and code that calls `setjmp` or `longjmp` is changed to return errors. | Both, because WebAssembly builds them on exception handling, which no API level allows ([Decided](#decided), item 6). A component that uses the feature is refused at pack and at load. |
| logs | `stdout` and `stderr` become the worker's log lines, stamped by the host. `stdin` is empty. | Nothing. |
| arguments and environment | Fixed in the package by the port's build. | Values from the node, because a service states what it is, not where it runs. |

**Enforced by** (planned): the pack refusals `clock_import` and `secure_random_undeclared`, which [sdk-next.md](sdk-next.md#law-checks-at-pack-time) plans, joined by `pack_refuses_a_component_that_exports_wasi_cli_run` and `pack_refuses_a_feature_outside_the_level`; and `a_cooperative_switch_changes_no_trace`, which runs a ported program with two cooperative threads twice under one seed and checks that the two traces are one.

## Worked case: ReGameDLL_CS

[ReGameDLL_CS](https://github.com/rehlds/ReGameDLL_CS) is the game library of a Half-Life-family Counter-Strike server. It holds the rules, the weapons, the players, the bots and their navigation, in about 149,000 lines of C++14 under the MIT license. Its port is planned in a repository of its own, and is on the [roadmap](roadmap.md#later). The port is the game library alone, and an engine is outside its scope. What follows reads the repository at commit `856e0d2361cf1f07bc004ad1c7f9aa3871030d33`. Paths are relative to its root.

### What it is

It is not a whole server. It is a shared library that an engine loads. The engine gives it a table of 160 functions (`enginefuncs_t`, `regamedll/engine/eiface.h`) for precaching, entities, traces, messages to players, console variables, files, random numbers and time, and takes back the game's tables, `DLL_FUNCTIONS` and `NEW_DLL_FUNCTIONS`, through `GiveFnptrsToDll`, `GetEntityAPI` and `GetNewDLLFunctions`. The engine owns the array of entities, runs the physics and the network, and calls the game once per frame (`StartFrame`) and for each entity whose `nextthink` has come. Time enters as `gpGlobals->time` and `frametime`, both `float`.

### What already fits

- **No threads, signals, `setjmp`, `mmap` or exceptions.** It builds with `-fno-exceptions`, as every C++ service on NoXerve does, and the only `throw` is in a compatibility file for one C++ standard library, which a WebAssembly build drops.
- **No assembly or x86 intrinsics outside the Windows build.** The SSE paths compile only where the Windows project defines them.
- **Randomness and time come through the engine**, or from a seeded integer generator over a table (`UTIL_SharedRandom*` in `regamedll/dlls/util.cpp`), so in WebAssembly they are inputs, and D1 holds.
- **ILP32 matches.** wasm32, like i386, has 32-bit pointers and `long`. The structures shared with the engine (`edict_t`, `entvars_t`, `globalvars_t`, `playermove_t`, `usercmd_t`) hold no `double` and no 64-bit integer, so the different alignment of 64-bit types in wasm32 does not move a field.
- **Floating point.** WebAssembly's strict IEEE arithmetic is close to the SSE2 builds. Player movement is shared with the players' prediction, but the server's result wins, so a difference in the last bit gives a correction, not a desynchronization. The engine makes every NaN canonical, as D1 asks. That changes no result unless the game keeps data in NaN payloads, which the first milestone checks.
- **RTTI** is used once (`dynamic_cast` in `regamedll/dlls/cbase.cpp`), and works with the defaults.

### What blocks it, ranked

1. **There is no engine to link it with.** The game and the engine share one address space. The game writes entity fields in memory the engine allocated (`ALLOC_PRIVATE` behind `operator new` in `regamedll/dlls/cbase.h`), keeps strings as offsets from `gpGlobals->pStringBase`, and reads console variables in place at about 236 sites. Components share no memory (S2), so the engine cannot be another component. The server side of an engine must be compiled into the same component, and the two linked statically, with `GiveFnptrsToDll` called directly. The engine cannot live in the host either, since game logic is none of H1 to H4 (W1). The original engine is a closed binary for i386, so this needs an engine available as source, and none is part of NoXerve. An engine is outside the port's scope, and no engine work starts unless one available as source is chosen.
2. **The license of the headers.** The MIT license covers ReGameDLL_CS's own code. Nine of the engine SDK headers it includes (`regamedll/engine/eiface.h` and others under `engine`, `common` and `public`) carry their original vendor's notice, which limits them to non-commercial use. No package is published while the headers carry that notice.
3. **Players send to a port on a node.** A player's client sends UDP datagrams to an address and a port. A service never listens on a node's port and reads no clock, so the frame loop and the port belong to a program at the edge (below), which is not built.
4. **Plugins attach by address.** The ReGame API (`IReGameApi`, through `CreateInterface` in `regamedll/dlls/API/CAPI_Impl.cpp`) has about 150 hook chains, and plugins also find symbols with `dlsym`, patch virtual tables and read fields at fixed offsets. That works only inside one address space. A plugin is compiled to WebAssembly and linked into the same component at build time, where `dlopen` finds it through `--dl-openable`. Plugins built for i386 cannot run.
5. **The filesystem module.** `FileSystem_Init` loads a file-system library with `dlopen` when the engine hands over its table, and stops the server if that fails (`regamedll/public/FileSystem.cpp`), for three `FileExists` calls. A WebAssembly build answers them through the engine instead.
6. **Build clean-up.** `regamedll/engine/osconfig.h` includes `link.h`, `elf.h`, `sys/sysinfo.h` and `dlfcn.h`, which wasi-libc lacks, and needs a branch for WASI. `-m32`, `-msse3`, the prebuilt i386 libraries and the linker script go. Direct writes (`regamedll.log`, `regamedll_error.txt`, navigation files with `creat`) move to `/data`, the reads of `/proc/self/cmdline` are stubbed, and `gettimeofday`, used only by a console command that measures performance, goes.
7. **Variadic functions.** `pfnAlertMessage`, `pfnClientCommand` and a few others are variadic. Inside one component they need nothing. They would need formatting on the game's side only if the engine's table were ever a WIT interface.

### How it could run on NoXerve, as analysis

This part is analysis, not part of the port. It assumes an engine available as source, which the port leaves out of its scope.

- **A match is a keyed object.** One component holds the engine's server side and the game. Each match is a key of a keyed object, so one worker at a time runs it, by a hold per key that NoXerve assigns, and calls for the match go to that worker ([sdk-next.md](sdk-next.md#objects-one-live-copy-per-key)).
- **The frame loop is at the edge.** A program at the edge owns the UDP port, keeps the tick with its own clock, and makes one call per frame to the match's object, with the frame number, the frame time, and the datagrams that arrived. The reply carries the datagrams to send. The frame's call is `once` with an effect key built from the match and the frame number, so the program at the edge may resend it and the frame runs once. The frame time sets `gpGlobals->time`, and the engine's random functions draw from `wasi:random/insecure`, so a frame is a function of its arguments and the match's state. Its node and port are facts of its deployment, and the game's package names neither.
- **Saving a match.** A keyed object saves its state before every reply. For a match at 100 frames a second, the engine's whole state is too large to write each frame. A frame is deterministic given its arguments and the answers of its imports (D1), and its only imports are the engine's random draws, which come from the call's pedigree and so come out the same again, and its log lines, which return nothing the frame reads. So the frame's arguments are enough. A keyed object saved as a log of its calls ([Decided](#decided), item 10) appends them before the reply leaves, saves the whole state at the start of each round, and a new holder after a failure replays the round's frames from the log to the same state. The fit is measured with the game library before that form is built.
- **Latency.** The call from the program at the edge crosses a link whenever the match's holder is on another node. Co-location by placement key is a later item of the [roadmap](roadmap.md#later), and until then a frame pays a hop.
- **Files.** Maps, configuration, bot profiles and navigation meshes are packed in `/assets`, read-only. Generated navigation files go to `/data`, and logs become the worker's log lines.
- **Memory.** Whether a match fits in the 4 GiB of a worker is what the first milestone measures. A server that needs more runs more matches on more workers, one key each.

**The first milestone needs no engine.** The game library alone, built for `wasm32-wasip3` against a stub of the 160 engine functions, shows that the clean-up of blockers 5 and 6 is complete, and gives the size of the component and of its memory. wasi-sdk-35 builds for that target today, so the milestone waits on no NoXerve work. Running a whole server would wait on the items of [What C services wait for](#what-c-services-wait-for) and on an engine, both outside the port.

## Limits of today's WebAssembly

Each limit is stated as of wasmtime 51 (20 November 2026) and its [proposal matrix](https://github.com/bytecodealliance/wasmtime/blob/release-51.0.0/docs/stability-wasm-proposals.md).

- **memory64.** Core memory64 is supported in wasmtime, but the component model's canonical ABI has no 64-bit memories yet. The gate is unreleased in the specification and wasmtime's support is incomplete and off ([component model explainer](https://github.com/WebAssembly/component-model/blob/main/design/mvp/Explainer.md)). wasi-sdk builds no wasm64 until it is settled. A worker therefore has at most 4 GiB of linear memory, which is accepted until the component model ships 64-bit memories. A worker that needs more is split into workers by key, or keeps its data in `blob` state and `/data`. NoXerve itself assumes no 64-bit pointers ([platform.md](platform.md#assumptions-the-design-avoids)).
- **Threads.** Wasmtime removed wasi-threads in version 47, creates no shared memory by default since version 40, and has not implemented shared-everything threads. The component model's parallel threads are unreleased. Cooperative threads, in WASI 0.3.3 and on by default for `wasm32-wasip3` in wasi-sdk-35, are incomplete and off in wasmtime. So today a C program on NoXerve has one thread. D1 turns threads off today. Once cooperative threads are complete and on by default, a C or C++ service may have several that take turns, as a planned narrowing of D1, and never several at once. Parallelism comes from workers either way.
- **Exceptions.** Wasm exception handling is at tier 1 in wasmtime, but wasmtime supports it only with its garbage collector built in, and the host does not build one. No level's list includes it, so the host refuses it at load ([security.md](security.md#webassembly-features)), and C++ is built with `-fno-exceptions`.
- **`setjmp` and `longjmp`.** wasi-sdk builds them on exception handling, with `-mllvm -wasm-enable-sjlj -lsetjmp`, so they are not available either. Code that uses them is changed to return errors.
- **SIMD.** Fixed-width 128-bit SIMD is at tier 1 and deterministic, so code written with `wasm_simd128.h` runs as is. Relaxed SIMD would be on in wasmtime by default, but its results may differ by chip. D1 asks that it be deterministic or off, and the engine turns it off at every level ([security.md](security.md#webassembly-features)), so a component that uses a relaxed instruction is refused when it loads and must use the fixed-width form. The engine also makes every NaN that an operation produces the canonical one, as D1 asks, so code that keeps data in NaN payloads, such as NaN-boxing in an interpreter, will lose that data and must box its values another way. x86 and Arm intrinsics do not compile for WebAssembly, and such code needs a path in `wasm_simd128.h` or a scalar one. Hot code that needs instructions WebAssembly lacks has no exception under H4 for a service, and only NoXerve's host has one.
- **Stack switching.** Typed continuations are at tier 3 in wasmtime, off by default and on x86-64 only. Green threads that a program implements itself, coroutines that switch stacks with assembly, and `ucontext` therefore do not port. A transformation of the compiled code that saves and restores the stack by hand can rewrite such code, at a cost in size and speed, and is the only route until stack switching is supported.
- **Tail calls** are at tier 1 and allowed. **Garbage collection** is off, since the host builds no collector. Neither changes anything for C and C++.

## Who owns what

| Mechanism | Owner |
|---|---|
| The canonical ABI in C and C++ | wit-bindgen's generators |
| Views, typed stubs, state handles and the `noxerve:bindings` section, in C and in C++ templates over it | `cargo noxerve bindings` |
| The section that records a component's laws, one for each SDK | that language's NoXerve SDK |
| Checking a component against its bindings, its manifest, its laws and its level | `cargo noxerve pack`, the same for every language |
| Refusing an import a call's law does not allow | the host, by one rule for every language (built for calls that read; the rest of the grade monitor planned) |
| POSIX calls that WASI lacks | the port layer, `libnx-port`, inside the component |
| The port, the clock and the frame loop of a real-time program | a program at the edge |
| Which node and port the edge program uses | its deployment |

## Decided

These questions were open in review and are now settled.

1. **The target is `wasm32-wasip3` only.** C services are built once the asynchronous platform interface is there, with no stage on `wasm32-wasip2` before it ([The target](#the-target)). One form of each service is kept, and its calls and spreads use level 2's async interface from the start.
2. **For C and C++, laws are declared only in `manifest.toml`.** The generated headers carry them from the manifest, and the packer's digest check keeps the two equal. There are no author macros or custom sections, since a second place would be a second owner of each law. Rust states its laws by receivers. The laws are those of [packages.md](packages.md#function-laws) today, and the C SDK is planned to follow the next Rust SDK ([sdk-next.md](sdk-next.md#functions-reads-or-changes)), with two laws, reads or changes, a function without a law line still refused, every change exactly once under a derived effect key, and a change cut short after its claim unknown and never run again.
3. **Packing requires NoXerve's generated bindings.** Every component must carry the section its NoXerve SDK writes, which records its laws and is what the packer checks. For C and C++ that section is `noxerve:bindings`. For Rust it is `noxerve:laws`, which the attribute form writes today, and the refusal applies to Rust once the next SDK's migration away from `[laws]` in `manifest.toml` is done, so that a Rust component that declares its laws in the manifest, such as `examples/hello`, still packs until then. The WIT stays the definition of the interface, which any toolchain may bind to call the service. The bindings have one owner, and the laws are always carried into the code ([Laws without a type system](#laws-without-a-type-system)).
4. **C++ is templates over the C layer,** so one generated layer carries the laws. The service's own types come from wit-bindgen's C++ generator once it is stable, and until then C++ uses the C types.
5. **No separate tool.** `cargo noxerve` gains `bindings c` and `bindings cpp`, also runs without Cargo as `cargo-noxerve noxerve …`, and the C SDK ships a CMake package. One packer keeps one set of checks.
6. **C++ services are built without exceptions** (`-fno-exceptions`). wasmtime supports WebAssembly exceptions only with its garbage collector built in, which would add a collector to every node's trusted engine. Errors go through return values, the C++ layer returns an expected-style `nx::result<T>` as Rust returns `Result`, and the SDK never throws. `cargo noxerve bindings cpp` and the CMake package set `-fno-exceptions`, and the packer refuses a component that uses the exception-handling feature, as the host does at load ([security.md](security.md#webassembly-features)). `setjmp` and `longjmp`, which WebAssembly builds on the same feature, are not available either.
7. **Cooperative threads come later, on `wasm32-wasip3`,** once wasmtime's support is complete and on by default, with a replay test that two runs under one seed give one trace (`a_cooperative_switch_changes_no_trace`). They are a planned narrowing of D1, which turns threads off today, and D1, [security.md](security.md#features-and-revocation) and [platform.md](platform.md) change when they land. The list then takes in the component model's cooperative threading, and nothing else of threads ([security.md](security.md#webassembly-features)). `pthread_create` and `std::thread` stay refused until then. Parallel threads stay refused.
8. **A ported program gets no clock.** Time is carried in by calls from the edge, which keeps decision 10 of [sdk-next.md](sdk-next.md#decided) and rule D1 for every language.
9. **A program at the edge owns any port that outside clients connect to,** along with the clock, and calls the service. Services get no import that listens. The node and the port are facts of the deployment, never of a package.
10. **Keyed objects saved as a log of their calls are designed, and measured before they are built.** A call is deterministic only given the answers of its imports (D1), so the form is limited to calls whose only imports are pedigree draws, which come out the same on replay, and output-only imports, which return nothing the call reads, such as log lines. Each such call's arguments are appended before the reply, the whole state is saved at points the object picks, and a new holder replays the log since the last of them. That replay rebuilds state from calls whose appends were made, and runs no call cut short again. A call cut short before its append stays unknown under its effect key, as the base rule of [sdk-next.md](sdk-next.md#exactly-once-in-noxerve) has it. The fit is measured with the game library of ReGameDLL_CS before the form is built.
11. **ReGameDLL_CS is a port of the game library alone, in its own repository.** An engine is outside its scope. Its first milestone is the game library built for `wasm32-wasip3` against a stub engine, with the clean-up of blockers 5 and 6. No package is published while the engine headers carry their vendor's notice, and no engine work starts unless an engine available as source is chosen.
12. **4 GiB per worker is accepted** until the component model ships 64-bit memories. A worker that needs more is split by key.

## Open points

- **One section name for every SDK.** C and C++ write `noxerve:bindings` and Rust writes `noxerve:laws`. Whether every SDK should write one shared section name is the owner's call.
- **Ports that need exceptions or `setjmp`.** A program that cannot be changed to return errors, such as one that unwinds with `setjmp` and `longjmp` through code it does not own, does not port today. This is revisited only if a real port needs it, and then against the cost of a collector in every node's trusted engine.

## Sources

- wasi-sdk: [release wasi-sdk-35](https://github.com/WebAssembly/wasi-sdk/releases/tag/wasi-sdk-35), [README](https://github.com/WebAssembly/wasi-sdk/blob/main/README.md), [SetjmpLongjmp.md](https://github.com/WebAssembly/wasi-sdk/blob/main/SetjmpLongjmp.md), [cooperative threads on p3](https://github.com/WebAssembly/wasi-sdk/pull/675)
- wasi-libc: [repository and headers](https://github.com/WebAssembly/wasi-libc)
- wasm-component-ld: [README](https://github.com/bytecodealliance/wasm-component-ld), [adapters](https://github.com/bytecodealliance/wasm-component-ld/blob/main/src/lib.rs)
- WASI: [v0.3.0](https://github.com/WebAssembly/WASI/releases/tag/v0.3.0), [v0.3.3](https://github.com/WebAssembly/WASI/releases/tag/v0.3.3), [WASI 0.3 announcement](https://bytecodealliance.org/articles/WASI-0.3)
- wit-bindgen: [C generator](https://github.com/bytecodealliance/wit-bindgen/blob/main/crates/c/README.md), [C async](https://github.com/bytecodealliance/wit-bindgen/blob/main/crates/c/src/lib.rs), [async core](https://github.com/bytecodealliance/wit-bindgen/blob/main/crates/core/src/async_.rs), [stream test in C](https://github.com/bytecodealliance/wit-bindgen/blob/main/tests/runtime/simple-stream/test.c)
- Component model: [explainer](https://github.com/WebAssembly/component-model/blob/main/design/mvp/Explainer.md), [binary format and thread built-ins](https://github.com/WebAssembly/component-model/blob/main/design/mvp/Binary.md), [dynamic linking](https://github.com/WebAssembly/component-model/blob/main/design/mvp/examples/SharedEverythingDynamicLinking.md)
- wasm-tools: [component linking](https://github.com/bytecodealliance/wasm-tools/blob/main/crates/wit-component/src/linking.rs)
- wasmtime: [stability tiers, 51](https://github.com/bytecodealliance/wasmtime/blob/release-51.0.0/docs/stability-tiers.md), [proposals, 51](https://github.com/bytecodealliance/wasmtime/blob/release-51.0.0/docs/stability-wasm-proposals.md), [release notes, 46](https://github.com/bytecodealliance/wasmtime/blob/release-46.0.0/RELEASES.md)
- ReGameDLL_CS: [repository](https://github.com/rehlds/ReGameDLL_CS), read at commit `856e0d2361cf1f07bc004ad1c7f9aa3871030d33`
