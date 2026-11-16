"""examples/skills-and-toolsets.md block 1, as written: the skills an instance gets. The class
reads `self.db`, which the page assumes; `app/toolsets.py` has the same class's `toolsets`."""

# mypy: disable-error-code="attr-defined"
# (added: the page's class reads `self.db`, which the page assumes and `self.toolsets` (block 3's))


# ---- examples/skills-and-toolsets.md block 1 (lines 127-167) ----
from functools import partial

from stonetread import Agent, RunStart, Skill

HOUSE_RULES = Skill(
    "house-rules", "이 workspace에서 지킬 것", "사람의 연락처와 계좌 번호는 적지 않는다.",
    preload=True,   # 짧아서 지침에 미리 싣는다
)


class Instances:
    async def skills(self, inst) -> list[Skill]:
        by_name: dict[str, Skill] = {}

        # Agent의 기본 스킬. Agent를 만든 쪽이 디렉터리로 낸다.
        for path in await self.db.agent_skill_dirs(inst.agent_id):
            skill = Skill.from_dir(path)
            by_name[skill.name] = skill

        # 인스턴스가 더한 스킬. 이름과 설명만 읽어 두고, 본문은 모델이 읽을 때 가져온다.
        # 기본 스킬과 이름이 같으면 인스턴스의 것이 이긴다.
        for row in await self.db.instance_skills(inst.id):
            by_name[row.name] = Skill(row.name, row.description, load=partial(self.db.skill_body, row.id))

        # 앱의 규칙은 마지막에 넣어서 인스턴스가 덮지 못하게 한다.
        by_name[HOUSE_RULES.name] = HOUSE_RULES

        # 프레임워크는 같은 이름이 둘이면 거절한다. 그래서 하나로 정한 목록을 넘긴다.
        return list(by_name.values())

    async def resolve(self, start: RunStart) -> Agent:
        inst = await self.db.active_instance(start.agent)
        base = await self.db.agent(inst.agent_id)  # 설치된 Agent의 기본값
        # ... 지침과 메모리 도구는 앱의 기억 정책 페이지와 같다.
        return Agent(
            start.agent,
            name=inst.name,
            model=inst.model or base.model,  # 모델이 없으면 Agent(..)가 받지 않는다
            skills=await self.skills(inst),
            toolsets=await self.toolsets(inst),   # 아래 "toolset"
        )
# ---- end of examples/skills-and-toolsets.md block 1 ----
