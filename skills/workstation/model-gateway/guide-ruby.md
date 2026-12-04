## Ruby guide

How to build, test and lint
- Run everything in the project's own Ruby and bundle: `bundle exec <command>`. A bare `rspec` or `rubocop` runs
  another version's gems and reports errors the repository does not have.
- Test the example you changed first: `bundle exec rspec spec/models/user_spec.rb:42`, then that file, then the suite.
- Lint and autocorrect the files you changed only: `bundle exec rubocop -a app/models/user.rb`.
- Type-check with `bundle exec srb tc` or `bundle exec steep check` only when the repository has `sorbet/` or a
  `Steepfile`.
- The repository's own check command is the one the run is held to.

Idioms that commonly break
- Read the Ruby and Rails version in `Gemfile.lock` before using an API: an example written for another version
  does not compile here, and `enum`, `where` and parameter filtering changed between Rails 5 and 8.
- Read the model, service or controller you are changing before you follow a pattern: its callbacks, its validations
  and its tests say more than a new file does.
- Autocorrect only inside your diff; a whole-tree `rubocop -a` rewrites code the run never touched.
- Add a gem with `bundle add` and bump one with `bundle update`; never hand-edit `Gemfile.lock`.
- Report the exact commands you ran and what they printed; a claim without them is not evidence.

What not to touch
- `Gemfile.lock`, `vendor/bundle` and `.bundle` unless a dependency really changed.
- `db/schema.rb` and generated files: change the migration and regenerate.
- Do not skip, `xit` or delete a failing test; fix the code or say why the test is wrong.

If this run has a language server
- Check its diagnostics after each edit, and use go-to-definition and references before renaming or changing a signature.
