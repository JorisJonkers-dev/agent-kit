## Kotlin guide

How to build, test and lint
- Compile what you changed: `./gradlew compileKotlin --offline` (or `compileTestKotlin`). Test one test:
  `./gradlew test --tests 'com.acme.UserTest.loads' --offline`, then the module, then the build.
- Lint with `./gradlew ktlintCheck` and `./gradlew detekt` when the build applies them; format the files you changed
  with `./gradlew ktlintFormat`.
- Keep the daemon, the configuration cache and `--offline` on: a cold cache fails to resolve, which is not a failure
  of the code.
- The repository's own check command is the one the run is held to.

Idioms that commonly break
- Never `!!`: use `?.`, `?: error("why")` or `requireNotNull(value) { "why" }`, and return a `sealed` result for a
  failure the caller has to handle.
- No `GlobalScope` and no hard-coded dispatcher: take a `CoroutineScope` or a `CoroutineDispatcher` as a parameter,
  and keep `runBlocking` for `main` and tests.
- A Java platform type arrives as `String!`: declare the type at the boundary and keep the `null` out of the public
  API rather than letting it through.
- A Kotlin multiplatform module's tests run per target (`jvmTest`, `iosSimulatorArm64Test`); run the one you changed.
- Read `gradle/libs.versions.toml` before adding a dependency, and add none without asking.
- Report the exact commands you ran and what they printed; a claim without them is not evidence.

What not to touch
- `gradle.lockfile` and `gradle/verification-metadata.xml` unless a dependency really changed.
- `build/`, `.gradle/` and generated sources under `build/generated`.
- Do not `@Ignore` or delete a failing test; fix the code or say why the test is wrong.

If this run has a language server
- `kotlin-lsp` imports the Gradle build before it answers, and needs a JDK on `PATH`; give it that time.
- Check its diagnostics after each edit, and use go-to-definition and references before renaming or changing a signature.
