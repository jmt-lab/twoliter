Files added to copies of `tests/projects/<project>` by the pint tests: a `Twoliter.lock` where
a project cannot load without one (`external-kit` takes its SDK from the lock), and a
`Twoliter.toml` for `guest-images-graph`, which is a buildsys fixture without one.

`local-kit/Twoliter.lock` is what `twoliter update` writes for `tests/projects/local-kit`, so the
network tests can pull its SDK. The `external-kit` digests are placeholders: its kit vendor does
not resolve.
