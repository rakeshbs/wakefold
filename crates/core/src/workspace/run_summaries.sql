SELECT r.agent_id, s.parent_agent_id, r.run_key,
       CASE WHEN r.paused AND r.status IN ('runnable','waiting') THEN 'paused'
            WHEN json_extract(last.event_json,'$.kind')='run_stopped' THEN 'stopped'
            ELSE r.status END AS status,
       CASE WHEN r.prompt_deleted=0 THEN
           (SELECT json_extract(event_json, '$.data') FROM run_events
            WHERE run_id=r.run_id ORDER BY sequence LIMIT 1) ELSE '' END AS task,
       CASE WHEN r.prompt_deleted=0 THEN
           (SELECT event_json -> '$.data' FROM
            (SELECT event_json FROM run_events WHERE run_id=r.run_id ORDER BY sequence LIMIT 2 OFFSET 1)
            WHERE json_extract(event_json, '$.kind')='turn_context') END AS turn_context,
       json_extract(last.event_json, '$.kind') AS latest_event, r.run_id, s.spawned_by_run_id,
       CASE WHEN r.reply_deleted=0 AND r.status IN ('completed','failed')
            THEN json_extract(last.event_json, '$.data') END AS outcome,
       r.prompt_deleted, r.reply_deleted,
       (SELECT json_group_array(json_object(
           'sequence', sequence,
           'text', COALESCE(json_extract(event_json, '$.data.progress'),
                             json_extract(event_json, '$.data.response.Progress'),
                             json_extract(event_json, '$.data.response.ToolCalls.text')),
           'tool', CASE WHEN json_extract(event_json, '$.kind')='tool_call_started' THEN
               CASE json_extract(event_json, '$.data.call.name') WHEN 'call_tool' THEN
                   COALESCE(json_extract(event_json, '$.data.call.arguments.tool_name'),
                            json_extract(event_json, '$.data.call.arguments.name'), 'call_tool')
               ELSE json_extract(event_json, '$.data.call.name') END END,
           'child_run', CASE WHEN json_extract(event_json, '$.kind')='tool_call_completed'
                             AND json_type(event_json, '$.data.value.run_id')='integer'
                             THEN json_extract(event_json, '$.data.value.run_id') END
        ) ORDER BY sequence) FROM run_events WHERE run_id=r.run_id AND (
           json_extract(event_json, '$.kind')='tool_call_started'
           OR (json_extract(event_json, '$.kind')='tool_call_completed'
               AND json_type(event_json, '$.data.value.run_id')='integer')
           OR (json_extract(event_json, '$.kind')='model_call_completed' AND
               COALESCE(json_extract(event_json, '$.data.progress'),
                        json_extract(event_json, '$.data.response.Progress'),
                        json_extract(event_json, '$.data.response.ToolCalls.text')) <> '')
        )) AS activity, last.sequence AS latest_sequence,
       COALESCE(r.model_override, json_extract(s.settings_json, '$.model')) AS model
FROM agent_runs r JOIN agent_sessions s USING(agent_id)
JOIN run_events last ON last.run_id=r.run_id AND last.sequence=(
    SELECT MAX(sequence) FROM run_events WHERE run_id=r.run_id)
WHERE r.chat_id=?1 AND r.status<>'reserved' ORDER BY r.run_id
