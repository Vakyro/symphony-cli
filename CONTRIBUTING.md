# Contribuir a Symphony

[English below](#contributing-to-symphony)

Cualquiera puede mandar un pull request. No necesitas permiso ni pertenecer al proyecto, y puedes escribir en español o en inglés.

## Pasos

1. Para un arreglo chico, manda el PR directo. Para una función nueva o un cambio de diseño, abre antes un [issue](https://github.com/Vakyro/symphony-cli/issues/new/choose) y lo platicamos.
2. Haz un fork, clónalo y crea una rama desde `main`:

   ```bash
   git clone https://github.com/TU-USUARIO/symphony-cli.git
   cd symphony-cli
   git switch -c fix/lo-que-arreglas
   ```

3. Haz el cambio con su prueba y corre la verificación completa:

   ```bash
   cargo install --locked cargo-nextest   # solo la primera vez
   cargo xtask check                      # formato, clippy y pruebas
   ```

4. Sube tu rama y abre el PR hacia `main`. Si es tu primera vez aquí, la CI espera a que un mantenedor la apruebe.

Necesitas Git y Rust 1.95 o más nuevo. En Windows también hace falta "Desarrollo para el escritorio con C++" de Visual Studio.

## Reglas que revisa cada PR

- Un tema por PR.
- Commits con [Conventional Commits](https://www.conventionalcommits.org/es/): `fix: …`, `feat: …`, `docs: …`.
- Sin `unwrap()` ni `expect()` fuera de las pruebas, y sin debilitar una prueba para que pase.
- Sin telemetría y sin leer credenciales de proveedores.
- Una dependencia nueva se justifica en el PR.
- Las pruebas no gastan cuota de nadie: usan `fake-agent`. Las que llaman a un CLI real solo corren si defines `SYMPHONY_LIVE=1`; gastan **tu** cuota y no se piden para un PR.
- Si cambias la interfaz, corre `INSTA_UPDATE=always cargo nextest run -p symphony-tui`, revisa el diff de los snapshots y agrega una captura.

El detalle está en [`CONSTRAINTS.md`](CONSTRAINTS.md), y el mapa del código en [`CLAUDE.md`](CLAUDE.md).

## Si usas un agente de código

Está bien; Symphony se construye así. Lee lo que generó antes de mandarlo, porque respondes por ello. Las fases, las bitácoras, `STATUS.md` y las ramas `phase/…` de [`AGENTS.md`](AGENTS.md) son para el trabajo interno: en un PR desde un fork no hacen falta.

## Trato

Critica el código, no a la persona. Se cierran los comentarios con ofensas o acoso. Los fallos de seguridad van por [`SECURITY.md`](SECURITY.md), no en un issue público.

Al contribuir aceptas que tu cambio se publique con la [licencia MIT](LICENSE).

---

# Contributing to Symphony

Anyone can send a pull request, in English or Spanish. You don't need to ask for permission.

1. Send small fixes directly. For a new feature or a design change, open an [issue](https://github.com/Vakyro/symphony-cli/issues/new/choose) first.
2. Fork the repo and branch from `main`.
3. Make the change, add a test, and run `cargo xtask check` (format, clippy and tests). It needs Rust 1.95+ and `cargo install --locked cargo-nextest`. On Windows you also need the Visual Studio "Desktop development with C++" workload.
4. Open the PR against `main`. On your first one, CI waits for a maintainer to approve it.

What every PR is checked for:

- One topic per PR, with [Conventional Commits](https://www.conventionalcommits.org/).
- No `unwrap()` or `expect()` outside tests, and no weakening a test to make it pass.
- No telemetry and no reading provider credentials.
- New dependencies are justified in the PR.
- Tests never spend anyone's quota: they use `fake-agent`. Tests against real CLIs only run with `SYMPHONY_LIVE=1`; they spend **your** quota and are not required.
- For interface changes, run `INSTA_UPDATE=always cargo nextest run -p symphony-tui`, review the snapshot diff and add a screenshot.

Using a coding agent is fine, but read what it wrote before you send it: you answer for it. The phases, logs and `phase/…` branches in [`AGENTS.md`](AGENTS.md) are for internal work and don't apply to PRs from forks.

Criticize code, not people; insults and harassment get closed. Report security problems through [`SECURITY.md`](SECURITY.md), not a public issue. Contributions are released under the [MIT license](LICENSE).
