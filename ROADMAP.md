# StoneTread roadmap

## 0.1.x

The priority is compatibility with [0.1.0](CHANGELOG.md) and fixes reproduced in real apps.
Track [bugs](https://github.com/budeul-ai/stonetread/issues?q=is%3Aissue+is%3Aopen+label%3Abug)
and [API proposals](https://github.com/budeul-ai/stonetread/issues?q=is%3Aissue+is%3Aopen+label%3Aenhancement).

| Question | Evidence for the next decision |
| --- | --- |
| Can most tools declare permissions without a custom gate? | Count declarations and gate callbacks in adopting apps. Record which checks require live identity or validated arguments. |
| Should one request cover zero, one or several agents? | Compare retries, duplicate messages and streamed results from apps using `append`, `respond_run` and `agui::dispatch`. |
| Can users recover after interruption? | Turn reports of missed events, duplicate effects or lost approvals into replay tests. |

## Propose a change

[Show the smallest example](https://github.com/budeul-ai/stonetread/issues/new/choose) with the current and desired call.
Maintainers link accepted changes to tests and release notes. Breaking changes need a migration example
and a separate minor release.
