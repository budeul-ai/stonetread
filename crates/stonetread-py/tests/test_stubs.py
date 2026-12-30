"""The stubs match the native module, and the package type-checks strictly."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

CRATE = Path(__file__).resolve().parent.parent


def test_the_stubs_match_the_module() -> None:
    done = subprocess.run(
        [sys.executable, "-m", "mypy.stubtest", "stonetread._native"],
        cwd=CRATE, capture_output=True, text=True, timeout=300,
    )
    assert done.returncode == 0, done.stdout + done.stderr


def test_the_package_type_checks_strictly() -> None:
    done = subprocess.run(
        [sys.executable, "-m", "mypy", "--strict", "python"],
        cwd=CRATE, capture_output=True, text=True, timeout=300,
    )
    assert done.returncode == 0, done.stdout + done.stderr


def test_callables_keep_their_signatures_and_invalid_hooks_are_rejected(tmp_path: Path) -> None:
    program = tmp_path / "tool_types.py"
    program.write_text(
        "from typing import assert_type\n"
        "from stonetread import Agent, AguiRunOptions, Answer, Approval, Author, PendingQuestion, PermissionInfo, ResponseStream, Runtime, Skill, tool\n"
        "from stonetread import CallOrigin, Subagent, TaskHandle, TaskInputObservation, TaskInputReceipt, TaskToolOutcome, ToolContext, agui_interrupt\n"
        "from stonetread import ToolConnection, ToolTarget\n"
        "from stonetread import RunTextCursor, RunTextEvent, Stream\n"
        "connection = ToolConnection('pass', 'user:lee')\n"
        "destination = ToolTarget('room', 'east')\n"
        "assert_type(connection.id, str)\n"
        "assert_type(connection.owner, Author | None)\n"
        "assert_type(destination.key, str)\n"
        "def view(q: PendingQuestion, by: Author) -> bool:\n"
        "    assert_type(q.connection, ToolConnection | None)\n"
        "    assert_type(q.target, ToolTarget | None)\n"
        "    assert_type(q.origin, CallOrigin)\n"
        "    assert_type(q.origin.is_delegated, bool)\n"
        "    return q.default_may_answer(by)\n"
        "Runtime(delegated_approvals=True, may_view_question=view)\n"
        "from stonetread import Collaboration, TaskDecision, TaskGraph, TaskNode, TaskObservation, TaskPlan, ToolEffect\n"
        "node = TaskNode('a', exclusive='scanner')\n"
        "assert_type(node.exclusive, str | None)\n"
        "TaskNode('b', exclusive=1)  # type: ignore[arg-type]\n"
        "graph = TaskGraph([node, TaskNode('b', after=('a',))])\n"
        "roots = {'a': TaskObservation('completed', usable=False), 'b': TaskObservation('pending')}\n"
        "assert_type(graph.plan(roots, max_active=1), TaskPlan)\n"
        "assert_type(graph.stop_all(roots).steps[0], TaskDecision)\n"
        "graph.plan({'a': 'completed'}, 1)  # type: ignore[dict-item]\n"
        "async def lead(thread: str, key: str, by: Author) -> Collaboration | None:\n"
        "    return Collaboration() if by.id == 'sam' else None\n"
        "Runtime(task_lead_policy=lead)\n"
        "Runtime(task_lead_policy=lambda t, k, by: None)\n"
        "Runtime(task_lead_policy=view)  # type: ignore[arg-type]\n"
        "assert_type(Subagent('child', 'Read', refuse_questions=True).refuse_questions, bool)\n"
        "async def task(rt: Runtime, ctx: ToolContext) -> None:\n"
        "    saved = RunTextCursor('room', 'r', 7)\n"
        "    events = rt.subscribe_run_text('room', 'r', by=Author('u'), after=saved)\n"
        "    assert_type(events, Stream[RunTextEvent])\n"
        "    assert_type((await anext(events)).cursor, RunTextCursor | None)\n"
        "    rt.subscribe_run_text('room', 'r', by='u', after=7)  # type: ignore[arg-type]\n"
        "    rt.subscribe_run_text('room', 'r')  # type: ignore[call-arg]\n"
        "    assert_type(ctx.origin, CallOrigin)\n"
        "    assert_type(await rt.task_for_request('t', 'r', 'u'), TaskHandle | None)\n"
        "    assert_type(await rt.task_for_request('t', request_id='r', by=Author('u')), TaskHandle | None)\n"
        "    await rt.task_for_request('t', 'r')  # type: ignore[call-arg]\n"
        "    await rt.task_for_request('t', 'r', None)  # type: ignore[arg-type]\n"
        "    t = await rt.start_task('t', 'a', 'Work', by='u', request_id='r', skills=['brief'], refuse_questions=False, reuse_thread_grants=True, task_timeout=7200)\n"
        "    await rt.answer_once('t', [], by=Author('u'), request_id='decision')\n"
        "    await t.steer_once('Revise', by='u', request_id='edit')\n"
        "    await rt.answer_once('t', [], by='u')  # type: ignore[call-arg]\n"
        "    await t.steer_once('Revise', by='u')  # type: ignore[call-arg]\n"
        "    assert_type(await t.deliver_event(by='u', source='s', event_id='e', reference='r'), TaskInputReceipt)\n"
        "    assert_type(await t.input_receipt(by='u', source='s', event_id='e'), TaskInputReceipt | None)\n"
        "    assert_type(await t.input_receipt(by='u', message_id='m'), TaskInputReceipt | None)\n"
        "    assert_type(await t.input_observation(by='u', message_id='m'), TaskInputObservation | None)\n"
        "    assert_type(await t.input_observation(by='u', source='s', event_id='e'), TaskInputObservation | None)\n"
        "    await t.input_observation(by='u', event_id='e')  # type: ignore[call-overload]\n"
        "    await t.input_receipt(by='u', source='s', event_id='e', message_id=None)\n"
        "    await t.input_receipt(by='u', source=None, event_id=None, message_id='m')\n"
        "    await t.input_receipt(by='u', source='s')  # type: ignore[call-overload]\n"
        "    await t.input_receipt(by='u', source='s', event_id='e', message_id='m')  # type: ignore[call-overload]\n"
        "    assert_type(await t.context_agents(by='u'), list[str])\n"
        "    assert_type(await t.tool_outcomes(by='u'), list[TaskToolOutcome])\n"
        "    from stonetread import RunRelations, RunToolOutcome, ToolDispatch, ToolResultRef, VerifiedToolResult\n"
        "    dispatch = await t.tool_dispatch((await t.tool_outcomes(by='u'))[0], by='u')\n"
        "    assert_type(dispatch, ToolDispatch | None)\n"
        "    result = await t.tool_result((await t.tool_outcomes(by='u'))[0], by='u')\n"
        "    assert_type(result, VerifiedToolResult | None)\n"
        "    if result:\n"
        "        pointer = assert_type(result.reference, ToolResultRef)\n"
        "        run = await rt.run_handle(pointer.run.thread_id, pointer.run.run_id, root_run_id=pointer.run.root_run_id)\n"
        "        assert_type(await run.relations(), RunRelations)\n"
        "        assert_type(await run.tool_call(pointer.tool_call_id), RunToolOutcome | None)\n"
        "        assert_type(await pointer.resolve(run, by='u'), VerifiedToolResult | None)\n"
        "    assert_type((await t.tool_outcomes(by='u'))[0].effect, ToolEffect)\n"
        "    assert_type((await t.tool_outcomes(by='u'))[0].toolset, str | None)\n"
        "    assert_type(await t.wait_for_questions(by='u'), list[PendingQuestion] | None)\n"
        "    for q in await rt.questions_for('t', by='u'):\n"
        "        agui_interrupt(q)\n"
        "async def stream(rt: Runtime) -> None:\n"
        "    options = AguiRunOptions(skills=['brief'])\n"
        "    assert_type(await rt.respond_with('t', 'a', {}, by='user:1', after=0, options=options), ResponseStream)\n"
        "    assert_type(await rt.respond_with('t', 'a', b'{}', by='user:1'), ResponseStream)\n"
        "    await rt.respond_with('t', 'a', {}, by='user:1', options={})  # type: ignore[arg-type]\n"
        "    assert_type(await rt.respond_run('t', 'a', {}, by='user:1'), ResponseStream)\n"
        "    await rt.respond_run('t', 'a', {}, by='user:1', after=0)  # type: ignore[call-arg]\n"
        "def may_answer(question: PendingQuestion, answer: Answer, by: Author) -> bool:\n"
        "    return by.name is not None\n"
        "Runtime(may_answer=may_answer, require_declared_permissions=True)\n"
        "Runtime(may_view_question=may_answer)  # type: ignore[arg-type]\n"
        "assert_type(Agent('a', model='mock').permissions(), list[PermissionInfo])\n"
        "a = Agent('a', model='mock', max_tool_calls=4, tool_call_limits={'search': 2})\n"
        "assert_type(a.max_tool_calls, int | None)\n"
        "assert_type(a.tool_call_limits, dict[str, int])\n"
        "Agent('a', model='mock', tool_call_limits={'search': '2'})  # type: ignore[dict-item]\n"
        "assert_type(Skill('a', 'A', load=lambda: 'one', revision='v1', approval=Approval()).revision, str | None)\n"
        "assert_type(Skill.from_dir('a', approval=Approval(remember=True), pin_content=True), Skill)\n"
        "assert_type(Skill.from_document('doc', {'ref': 'text'}).with_name('x'), Skill)\n"
        "Skill.from_document('doc', {'ref': b'bytes'})  # type: ignore[dict-item]\n"
        "Skill('a', 'A', 'one', approval=True)  # type: ignore[arg-type]\n"
        "from stonetread.tools import ask_user\n"
        "Approval(remember=True, upto='invalid')  # type: ignore[arg-type]\n"
        "@tool(approval=Approval(remember='rooms:{count}', upto='always'))\n"
        "def seats(count: int) -> str:\n"
        "    '''Read the seat count.'''\n"
        "    return str(count)\n"
        "assert_type(seats.fn(2), str)\n"
        "assert_type(ask_user().fn, None)\n"
        "seats.fn('wrong')  # type: ignore[arg-type]\n"
        "from stonetread import FinishedRun\n"
        "class Feed:\n"
        "    observe_stops = True\n"
        "    def run_finished(self, rt: Runtime, run: FinishedRun) -> None: ...\n"
        "Runtime(observers={'feed': Feed()})\n"
        "Runtime(task_observers={'receipt': 42})  # type: ignore[dict-item]\n"
        "Runtime(observers={'feed': 42})  # type: ignore[dict-item]\n"
    )
    checked = subprocess.run(
        [sys.executable, "-m", "mypy", "--strict", "--warn-unused-ignores", str(program)],
        cwd=CRATE, capture_output=True, text=True, timeout=300,
    )
    assert checked.returncode == 0, checked.stdout + checked.stderr
