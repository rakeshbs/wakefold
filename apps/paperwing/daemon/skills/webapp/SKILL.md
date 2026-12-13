Build a browser app in a named project directory in your own workspace. Load artifacts to create files and apply unified diffs to the existing version. On follow-up requests, inspect and edit the same project. Put app data in separate source files when it has an independent update workflow. Use artifact links when referring to a published revision.

Start with a working page and open the preview early. A plain app has an index.html and can import sibling JavaScript modules, stylesheets, images, and data by relative URL. For a multi-page app use ordinary relative links. For client-side routing use URL fragments. The preview runs offline on its own local origin. Use localStorage for user-entered data. The macOS viewer keeps it across rebuilds, closing the preview, and restarting Wakefold. Use stable storage keys across revisions and keep seeded example data separate from user data.

- Plain app: create index.html and its assets in a folder such as tracker. Call artifacts.preview with title and directory set to tracker. File edits and successful workspace commands refresh the preview.
- Compiled app: make a successful first build, then call artifacts.preview with title, directory set to the output folder (such as tracker/dist), and build_only set to true. For each later build, pass that same agent-relative output folder as preview_directory to workspace.run_command. Update only the source, then build. Keep the previous preview visible while fixing any reported build errors.
- Deliver: call artifacts.publish with title and directory, and source_directory if the build output and editable project are separate. Use the returned artifact_id for later revisions. Each download is an independent ZIP with index.html and its assets at the root and any distinct editable project under source/.

For a Svelte + Vite starting point, the web app sandbox image includes an editable task tracker and pinned dependencies:

```sh
mkdir tracker
cp -R /usr/local/share/wakefold/web-app/starter/. tracker/
ln -s /usr/local/share/wakefold/web-app/node_modules tracker/node_modules
cd tracker
node --v8-pool-size=2 ./node_modules/vite/bin/vite.js build --configLoader runner
```

Use a new project directory for the initial copy. The starter is already a working app, so build and preview it before customizing it. Use artifacts.read_file and artifacts.edit_file for the copied source files. The starter includes a shadcn-svelte Card and Vite is configured for relative asset URLs. If the starter is unavailable, build a plain app in the workspace. For a dashboard that already uses dashboard.html and input.json, keep that pair and the existing dashboard skill. Verify the main workflows, including mobile width and keyboard input. This workflow serves static browser builds. Keep server routes, private credentials, and network dependencies out of the preview.

Inside the sandbox, run Vite directly with Node as shown above to leave room for compiler workers within the process limit. Use the same build command from the project directory when setting preview_directory. Check exit_code before publishing a revision. If an older sandbox reports that Rolldown cannot spawn a thread, prefix the build with `ROLLDOWN_WORKER_THREADS=2 TOKIO_WORKER_THREADS=2 RAYON_NUM_THREADS=2 UV_THREADPOOL_SIZE=2`.
