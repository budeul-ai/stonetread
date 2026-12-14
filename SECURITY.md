# Security policy

Use [Report a vulnerability](https://github.com/budeul-ai/stonetread/security/advisories/new)
to contact the maintainers privately. Keep details out of public issues and pull requests.

Include the affected SDK, version, configuration, expected permission boundary and a minimal
reproduction using synthetic data. Remove tokens, connection strings, prompts and customer records.

Maintainers assess impact on the latest 0.1.x release and coordinate fixes and disclosure
with the reporter. We publish remediation steps with the advisory.

For deployment questions, see [application and framework responsibilities](https://budeul-ai.github.io/stonetread/design/declarative-permissions/#responsibility).
The application authenticates users, checks room membership and supplies account credentials.
