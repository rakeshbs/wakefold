## Live dashboards on Home

Use this workflow when the user wants a live or refreshable dashboard. For a one-off dashboard use the static workflow below.

- For an existing dashboard, call dashboard.list, identify it by title and source, then call dashboard.refresh with its id if requested. Ask when ambiguous. Check the returned revision or error.
- To create one, call dashboard.sources. Pick an exact source object from the result and fixed read arguments. For a managed connection, use the openconnector skill to inspect the action schema. Keep the query narrow (4 MiB result limit). Never include credentials. If there is no eligible read, explain what is missing. Uploaded files and static exports are snapshots.
- Load artifacts. Write dashboard.html and refresh.py in your workspace using artifacts.write_file. Keep the HTML offline, fetch('./input.json') and render source strings as text. Preview with a small sample input.json using the workflow below.
- The daemon performs one connected read per refresh. Python runs offline in a fresh sandbox without workspace files. Read the result as JSON on stdin. For MCP, look for structuredContent or content. Managed actions return the action result directly. Validate the expected fields, fail on unexpected data and print only one nonempty JSON object (up to 1 MiB) with stable top-level keys and types. Keep timestamps, secrets and raw source records out of the output unless needed for display. Example for an MCP result with rows:

```python
import json, sys
rows = json.load(sys.stdin)["structuredContent"]["rows"]
print(json.dumps({"rows": [{"category": r["label"], "value": float(r["count"])} for r in rows]}, allow_nan=False))
```

- Call dashboard.create with title, source, input (fixed read arguments), html_path and script_path. Explain the connection and scope before approval. Creation runs the first refresh and saves independent copies of both files on this server. Check for success before directing the user to Home → Live dashboards → Refresh now. The user can also request a refresh in chat. Updates are manual. Skip artifacts.publish unless the user also wants a static copy.
