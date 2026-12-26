"""Independent root decisions use the native SDK, including after a reconnect."""

from __future__ import annotations

import asyncio
from dataclasses import replace

import pytest

from stonetread import (
    Agent, Collaboration, InvalidArgumentError, InvalidIdError, MemoryStore, Runtime,
    TaskGraph, TaskNode, TaskObservation, TaskPlan,
)
from stonetread.testing import Pause, Reply, ScriptedProvider, Text


def graph() -> TaskGraph:
    return TaskGraph([
        TaskNode("publish", ("check", "audit")),
        TaskNode("check", ("collect",)),
        TaskNode("audit", ("collect",)),
        TaskNode("collect"),
        TaskNode("other"),
    ])


def actions(plan: TaskPlan) -> list[str]:
    return [item.action for item in plan.steps]


def test_validates_nodes_and_prerequisites() -> None:
    for nodes in [
        [], [TaskNode("")], [TaskNode("not valid")],
        [TaskNode("a"), TaskNode("a")], [TaskNode("a", ("missing",))],
        [TaskNode("a", ("a",))], [TaskNode("a"), TaskNode("b", ("a", "a"))],
        [TaskNode("a", ("b",)), TaskNode("b", ("a",))],
    ]:
        with pytest.raises((InvalidArgumentError, InvalidIdError)):
            TaskGraph(nodes)
    topology = graph()
    assert topology.contains("audit") and not topology.contains("missing")
    assert topology.requires("publish", "collect")
    assert not topology.requires("audit", "check")
    assert not topology.requires("publish", "publish")


def test_counts_reservations_and_waits_before_selecting_starts() -> None:
    topology = graph()
    state = {name: TaskObservation("pending") for name in ["check", "audit", "publish", "other"]}
    state["collect"] = TaskObservation("completed")
    for live in (TaskObservation("reserved"), TaskObservation("running"), TaskObservation("queued"),
                 TaskObservation("waiting"), TaskObservation("waiting_input")):
        state["other"] = live
        plan = topology.plan(state, max_active=2)
        assert actions(plan) == ["wait", "start", "wait", "settled", "wait"]
        assert plan.active == 1 and not plan.settled
        assert not plan.steps[0].ready and plan.steps[2].ready
        assert "start" not in actions(topology.plan(state, 0))
    state["check"] = TaskObservation("pending", available=False)
    assert actions(topology.plan(state, 2)) == ["wait", "wait", "start", "settled", "wait"]


def test_failure_and_withheld_results_propagate_without_rewriting_history() -> None:
    topology = graph()
    for blocked in (TaskObservation("completed", usable=False), TaskObservation("expired"),
                    TaskObservation("cancelled"), TaskObservation("failed"), TaskObservation("skipped")):
        plan = topology.plan({
            "collect": blocked, "check": TaskObservation("completed"),
            "audit": TaskObservation("reserved"), "publish": TaskObservation("pending"),
            "other": TaskObservation("pending"),
        }, 2)
        assert actions(plan) == ["skip", "settled", "cancel", "settled", "start"]
        assert plan.steps[0].blocked_by == "check"
        assert plan.steps[1].status == "completed"
        assert plan.steps[2].blocked_by == "collect"

    state = {key: TaskObservation("completed") for key in ("collect", "check", "audit")}
    state.update(publish=TaskObservation("pending"), other=TaskObservation("pending"))
    assert topology.plan(state, 1).steps[0].action == "start"
    state.update(publish=TaskObservation("running"), audit=TaskObservation("completed", usable=False))
    stopping = topology.plan(state, 1)
    assert stopping.steps[0].action == "cancel" and stopping.steps[0].blocked_by == "audit"
    assert stopping.steps[4].action == "wait"
    state["publish"] = TaskObservation("cancelled")
    confirmed = topology.plan(state, 1)
    assert confirmed.steps[0].action == "settled" and confirmed.steps[4].action == "start"


def test_stop_requests_do_not_confirm_cancellation() -> None:
    topology = graph()
    state = {
        "publish": TaskObservation("pending"), "check": TaskObservation("running", stop=True),
        "audit": TaskObservation("pending"), "collect": TaskObservation("completed"),
        "other": TaskObservation("reserved"),
    }
    plan = topology.plan(state, 2)
    assert actions(plan) == ["skip", "cancel", "wait", "settled", "wait"]
    assert plan.active == 2 and not plan.settled
    stop = topology.stop_all(state)
    assert actions(stop) == ["skip", "cancel", "skip", "settled", "cancel"]
    assert not stop.settled
    assert topology.stop_all({key: TaskObservation("cancelled") for key in state}).settled


def test_needs_one_observation_per_node() -> None:
    topology = TaskGraph([TaskNode("read")])
    with pytest.raises(InvalidArgumentError):
        topology.plan({}, 1)
    with pytest.raises(InvalidArgumentError):
        topology.stop_all({"other": TaskObservation("pending")})
    with pytest.raises(InvalidArgumentError):
        topology.plan({"read": TaskObservation("lost")}, 1)  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        topology.plan({"read": TaskObservation("pending")}, True)


def test_deep_graph_is_iterative() -> None:
    ids = range(4096)
    topology = TaskGraph([TaskNode(str(i), (str(i - 1),) if i else ()) for i in reversed(ids)])
    assert topology.requires("4095", "0")
    plan = topology.plan({str(i): TaskObservation("pending" if i else "failed") for i in ids}, 1)
    assert plan.steps[0].action == "skip"
    assert plan.steps[-1].action == "settled"


@pytest.mark.asyncio
async def test_recovers_existing_roots_and_confirms_cancellation() -> None:
    topology = TaskGraph([TaskNode("first"), TaskNode("second", ("first",))])
    pause = Pause()
    model = ScriptedProvider([Text("private result"), Reply.text("later").pause_after(0, pause)])
    store = MemoryStore()

    def host() -> Runtime:
        return Runtime(store=store, model_providers=[model], flush_interval=0.002,
                       agents=[Agent("worker", model="scripted", collaboration=Collaboration())])

    async with asyncio.timeout(25):
        async with host() as first:
            task = await first.start_task("thread", "worker", "First", by="user:sam", request_id="one")
            assert (await task.wait()).status == "completed"
        async with host() as runtime:
            updates = runtime.watch_tasks("thread", by="user:sam")
            try:
                [saved] = await anext(updates)
            finally:
                await updates.aclose()
            replay = await runtime.start_task("thread", "worker", "First", by="user:sam", request_id="one")
            assert replay.id == saved.id
            observed = TaskObservation(saved)
            with pytest.raises(InvalidArgumentError):
                topology.plan({"first": observed, "second": observed}, 1)
            with pytest.raises(InvalidArgumentError):
                topology.plan({"first": TaskObservation(replace(saved, parent_id="parent")),
                               "second": TaskObservation("pending")}, 1)
            plan = topology.plan({"first": observed, "second": TaskObservation("pending")}, 1)
            assert "private result" not in repr(plan)
            assert actions(plan) == ["settled", "start"]
            second = await runtime.start_task("thread", "worker", "Second", by="user:sam", request_id="two")
            try:
                await pause.entered()
                live = await runtime.task_handle("thread", second.id)
                stop = topology.stop_all({"first": observed, "second": TaskObservation(await live.snapshot())})
                assert not stop.settled and stop.steps[1].action == "cancel"
                await live.cancel()
            finally:
                pause.release()
            finished = await second.wait()
            assert finished.status == "cancelled"
            assert topology.stop_all({"first": observed, "second": TaskObservation(finished)}).settled
    model.assert_done()
