# OpenUI reply tests

From this directory, run `npm ci`, `npx playwright-core install chromium`, and `npm test`.
To use an existing Chromium installation, set `PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH` to its executable.
The tests load Paperwing’s bundled renderer and run locally.
