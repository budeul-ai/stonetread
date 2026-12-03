import trace from './room-trace.json';

export const modules = {
  app: {name: '예약 앱', detail: 'FastAPI · AG-UI'},
  model: {name: 'ModelProvider', detail: 'ScriptedProvider'},
  engine: {name: 'Runtime', detail: 'Rust Engine'},
  store: {name: 'Store', detail: 'MemoryStore'},
  tool: {name: '서버 도구', detail: 'reserve_room'},
};

// Directions are relative to the Engine. Repeated hops are distinct model calls.
export const scenes = {
  request: {name: '요청 접수', heading: '요청을 받은 런타임이 메시지와 run 예약을 함께 기록합니다.',
    status: {app: '민아 · 신청', engine: '첫 run 접수', store: '메시지 + 실행 예약'},
    wires: {app: ['in', 'respond()'], store: ['out', '메시지 + run']}, hops: [['app', 'in'], ['store', 'out']]},
  approval: {name: '승인 대기', heading: '엔진이 승인 질문을 저장하고 첫 run의 중단을 화면에 전달합니다.',
    status: {app: '승인 요청 수신', engine: 'run 1 · interrupted', store: '열린 질문 1개', tool: '승인 대기'},
    wires: {store: ['out', '질문 저장'], app: ['out', 'SSE · interrupt']}, hops: [['store', 'out'], ['app', 'out']]},
  continued: {name: '승인 후 실행', heading: '담당자가 승인하면 후속 run이 예약 함수를 실행합니다.',
    status: {app: '준 · 승인', engine: 'run 2 · ' + trace.approved.outcome, model: '최종 답변', store: '결과 기록', tool: '예약 확정'},
    wires: {app: ['in', 'answer()'], tool: ['both', '실행 / 반환'], model: ['both', '결과 / 최종 응답'], store: ['out', '결과 저장']},
    hops: [['app', 'in'], ['tool', 'out'], ['tool', 'in'], ['model', 'out'], ['model', 'in'], ['store', 'out']]},
};

export function diagramLayout(compact) {
  const width = compact ? 340 : 700, height = compact ? 365 : 362;
  const middle = width / 2, side = compact ? 79 : 118;
  const cy = height / 2;
  const nodes = {
    app: {x: side, y: 48}, model: {x: width - side, y: 48},
    engine: {x: middle, y: cy}, store: {x: side, y: height - 48}, tool: {x: width - side, y: height - 48},
  };
  for (const [key, node] of Object.entries(nodes)) {
    node.w = key === 'engine' ? (compact ? 156 : 173) : (compact ? 145 : 180);
    node.h = key === 'engine' ? 84 : 75;
  }
  const wires = {};
  for (const key of ['app', 'model', 'store', 'tool']) {
    const node = nodes[key];
    const vertical = node.y < cy ? -1 : 1;
    const portX = middle + (node.x < middle ? -1 : 1) * (compact ? 35 : 48);
    const startY = cy + vertical * (nodes.engine.h / 2);
    const endY = node.y - vertical * (node.h / 2);
    const trackY = (startY + endY) / 2;
    wires[key] = {
      points: [[portX, startY], [portX, trackY], [node.x, trackY], [node.x, endY]],
      labelX: compact ? node.x : (node.x + portX) / 2, labelY: trackY - 8,
    };
  }
  return {width, height, nodes, wires};
}
