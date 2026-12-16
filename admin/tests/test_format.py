"""Round-trip the bundled browser formatter through the SDK parser."""

import json
import subprocess
from importlib.resources import files

import pytest
from stonetread import AgentSpec

RENDER = """
import { readFileSync } from 'node:fs';
const { serializeDefinition } = await import(process.argv[1]);
const spec = JSON.parse(readFileSync(0, 'utf8'));
console.log(JSON.stringify(['YAML','JSON'].map(f => serializeDefinition(spec, f))));
"""


def rendered(spec):
    asset = files("stonetread_admin").joinpath("assets", "format.mjs")
    result = subprocess.run(
        ["node", "--input-type=module", "-e", RENDER, asset.as_uri()],
        input=json.dumps(spec.to_dict(), sort_keys=True),
        capture_output=True,
        text=True,
        check=True,
    )
    yaml, raw = json.loads(result.stdout)
    assert yaml.startswith("key:")
    assert AgentSpec.from_yaml(yaml).to_dict() == spec.to_dict()
    assert AgentSpec.from_json(raw).to_dict() == spec.to_dict()
    return yaml


@pytest.mark.parametrize(
    "prompt",
    [
        "single line",
        "  first\n  indented\n# literal\n",
        "한글\n\n🙂 <script>test</script>",
        "end\n\n",
        "control\tline\r\nend",
        "unicode\u2028line\u2029separator",
    ],
)
def test_last_instruction_keeps_exact_whitespace(prompt):
    record = {"key": "ops", "model": "balanced", "instructions": prompt}
    rendered(AgentSpec.from_json(json.dumps(record)))


def test_reference_selectors_remain_distinct():
    draft = {
        "key": "ops",
        "model": {"provider": "local", "name": "sample"},
        "instructions": "review\nreport\n",
        "params": {"thinking": False, "temperature": 0},
        "tools": ["notes", {"use": "save", "approval": True}],
        "skills": [{"use": "docs", "preload": True}],
        "toolsets": [
            {"use": "inbox", "account": "qa", "tools": []},
            {"use": "github", "tools": ["issues"]},
            "chat",
        ],
        "subagents": [{"key": "worker", "description": "review"}],
        "metadata": {"label": "a: b", "empty": [], "nested": {"nullable": None}},
    }
    yaml = rendered(AgentSpec.from_json(json.dumps(draft)))
    assert '  - use: "inbox"' in yaml and "    tools: []" in yaml
    assert "    approval: true" in yaml
