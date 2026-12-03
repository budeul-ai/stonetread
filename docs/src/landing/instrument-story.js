export const period = 12;
export const stillTime = 163 / 30;
export const phases = [
    {at: 0, name: '요청 접수', part: 'Runtime', detail: 'runtime.run(…)'},
    {at: 0.19, name: '모델에 문맥 전달', part: 'ScriptedProvider', detail: 'Message → ToolCall'},
    {at: 0.39, name: '날씨 도구 실행', part: 'weather', detail: 'weather(city="서울")'},
    {at: 0.62, name: '도구 결과로 응답 생성', part: 'ScriptedProvider', detail: '서울: 맑음, 12도'},
    {at: 0.82, name: '답변 스트리밍', part: 'AG-UI', detail: 'TEXT_MESSAGE_CONTENT'},
];
