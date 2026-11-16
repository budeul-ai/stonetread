"""The framework's own tools: `ask_user`, with which a model asks a person.

`ask_user()` lets the model pick whether the run waits for the answer; `ask_user(wait=True)` always
waits (the run ends on the question), `ask_user(wait=False)` never waits (the answer arrives later
as a message).
"""

from ._native import ask_user

__all__ = ["ask_user"]
