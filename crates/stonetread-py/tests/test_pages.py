"""The standalone API reference lists each public Runtime call with its signature."""

from __future__ import annotations

import inspect
import re
from html import unescape
from pathlib import Path

from typing import get_type_hints

from stonetread import QuestionPage, Runtime


def test_html_reference_matches_public_runtime_signatures() -> None:
    # Consumers can inspect the installed read API without resolving private stubs.
    for read in (Runtime.public_messages, Runtime.tasks_for_requests, Runtime.open_task,
                 Runtime.run_progress, Runtime.questions_for, Runtime.watch_tasks, QuestionPage.task_context):
        assert "return" in get_type_hints(read)
    reference = Path(__file__).resolve().parents[3] / "docs/design/python-api.html"
    # Search indexes the leading code in a paragraph and the first cell of a table row.
    entries = re.findall(r'<(?:th scope="row"|p)><code>([^<]+)</code>', reference.read_text())
    signatures = {unescape(code) for code in entries}
    for name, method in inspect.getmembers(Runtime, inspect.isfunction):
        if name.startswith("_") and name != "__init__":
            continue
        signature = inspect.signature(method)
        parameters = [
            parameter.replace(annotation=inspect.Parameter.empty)
            for parameter in signature.parameters.values() if parameter.name != "self"
        ]
        args = signature.replace(parameters=parameters, return_annotation=inspect.Signature.empty)
        if name == "__init__":
            expected = f"Runtime{args}"
        else:
            prefix = "await " if inspect.iscoroutinefunction(method) else ""
            expected = f"{prefix}runtime.{name}{args} → {signature.return_annotation}"
        assert expected in signatures, expected
