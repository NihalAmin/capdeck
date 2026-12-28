# Contributing to CapDeck

Bug reports, ideas and pull requests are all welcome. Reports from capture cards other than the MacroSilicon MS2131 are especially useful, because that's the only one tested so far.

## Report a bug or suggest an idea

[Open an issue](https://github.com/NihalAmin/capdeck/issues/new/choose) and pick a form. It asks for what's needed to find the problem. Please search the existing issues first, and use one issue per problem.

Issues are public, so don't include passwords or other private details, and check your screenshots for them.

## Send a pull request

1. For anything bigger than a small fix, open an issue first so we can agree on the idea.
2. Fork the repository and make a branch.
3. Make your change. Keep it to one topic, and add a test if it has logic that can break.
4. Run `cargo test`. The tests don't need a capture card.
5. Open the pull request and fill in the template.

**Good to know**
- Low delay comes first. If a change costs time per frame, say how much; **View > Performance overlay** shows it.
- Please avoid new dependencies unless there's no reasonable way around them.
- Leave the version number alone. It changes when a release is made.

By sending a pull request, you agree that your change is released under CapDeck's license, [GPLv3](LICENSE).
