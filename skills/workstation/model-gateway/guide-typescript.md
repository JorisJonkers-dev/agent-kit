## TypeScript guide

How to build, test and lint
- Use the package manager the lockfile names (`pnpm-lock.yaml`, `yarn.lock`, `package-lock.json`); never mix them.
- Type-check: `<pm> exec tsc --noEmit` (or the `typecheck` script). Test and lint with the `test` and `lint` scripts
  in `package.json`. Read them before inventing a command.
- Run the tests of the files you changed first (the runner's path filter), then the suite.
- The repository's own check command is the one the run is held to.

Idioms that commonly break
- `strict` mode is on: no implicit `any`, no unchecked index access. Narrow with a type guard rather than `as`.
- Never `// @ts-ignore`, and no `any` or `as` to make an error go away; fix the type. A `// @ts-expect-error` carries
  a comment saying what it hides.
- `null` and `undefined` are different: check what an API returns before using `?.` or `??` on it.
- ESM imports need the file extension the project's `moduleResolution` expects; use the same style as the
  neighbouring files, and keep `import type` for types. Keep a module's ESM/CJS style as it is.
- Promises: always `await` or return them; an un-awaited promise hides failures. In `async` loops use
  `Promise.all` only when the calls are independent.
- Exhaustive `switch` on a union: end with a `never` check so a new member is a compile error.
- Keep tests deterministic: no real network, no wall-clock sleeps; use fake timers.
- Type-check and run the tests before you call it done; never weaken a test or a type to make it pass.

What not to touch
- Lockfiles unless a dependency really changed; never hand-edit one, and add no dependency without asking.
- `dist/`, `build/`, generated types and `node_modules/`.
- Do not skip, `.skip` or delete a failing test; fix the code or say why the test is wrong.

If this run has a language server
- Check its diagnostics after each edit, and use go-to-definition and references before renaming or changing a type.
