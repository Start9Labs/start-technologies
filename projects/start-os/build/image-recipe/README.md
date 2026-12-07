# StartOS Image Recipes

`live-build` assembles the StartOS live and installer images inside the Debian
Docker builder defined here. Run the owning recipes from the repository root:

```bash
make start-os-iso PLATFORM=x86_64
make start-os-img PLATFORM=raspberrypi
```

See [StartOS build prerequisites](../../AGENTS.md#prerequisites) for Docker,
architecture emulation and image tooling. `run-local-build.sh` is the recipe's
container wrapper and accepts the prepared StartOS `.deb` path.

Generic x86, ARM and RISC-V images select their kernel and related packages
through the trixie-backports preferences in `build.sh`. Generic x86 and ARM use
Debian-signed kernels. Raspberry Pi uses a pinned Raspberry Pi archive version;
both `rpi-v8` and `rpi-2712` packages must remain available. The root
[kernel-security review requirements](../../../../AGENTS.md#releases) govern
release validation.
