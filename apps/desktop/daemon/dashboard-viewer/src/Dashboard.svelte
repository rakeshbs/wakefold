<script>
  import { onMount, untrack } from 'svelte';
  import { BarChart, LineChart } from 'layerchart/svg';
  import { scalePoint } from 'd3-scale';
  import * as Card from '$lib/components/ui/card/index.js';
  import { NativeSelect, NativeSelectOption } from '$lib/components/ui/native-select/index.js';
  import { Skeleton } from '$lib/components/ui/skeleton/index.js';

  let { initial } = $props();
  let current = $state(untrack(() => initial));
  let local = $state(null);
  let filename = $state('');
  let error = $state('');
  let choice = $state('');
  let loading = 0;

  const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
  const maxFileBytes = 4 * 1024 * 1024;
  const categoricalScale = scalePoint().padding(0.3);

  let view = $derived(current.view);
  let input = $derived(current.live ? current.input : local);
  let rows = $derived(input?.rows ?? []);
  let categories = $derived(view?.filter ? [...new Set(rows.map(row => row[view.filter.field]))].sort() : []);
  let visible = $derived(choice === '' || !view?.filter || !categories.includes(choice)
    ? rows : rows.filter(row => row[view.filter.field] === choice));

  function apply(event) {
    const next = event.detail;
    if (next.dashboard_id !== current.dashboard_id || next.view?.filter?.field !== view?.filter?.field) {
      choice = '';
    }
    current = next;
  }

  onMount(() => {
    if (!current.live) {
      fetch('./input.json').then(async response => {
        if (!response.ok) return;
        const blob = await response.blob();
        if (!loading) await loadInput(new File([blob], 'input.json'));
      }).catch(() => {}); // A standalone HTML export can still use the file picker.
    }
  });

  function choose(event) {
    const file = event.currentTarget.files?.[0];
    if (!file) return;
    return loadInput(file);
  }

  async function loadInput(file) {
    const attempt = ++loading;
    try {
      if (file.size > maxFileBytes) throw new Error('Choose a data file under 4 MiB.');
      let parsed;
      try { parsed = JSON.parse(await file.text()); }
      catch { throw new Error('The selected file is not valid JSON.'); }
      if (parsed?.schema_version !== 1 || !Array.isArray(parsed.rows)) {
        throw new Error('Expected a Wakefold input file with schema version 1 and a rows array.');
      }
      const fields = Object.entries(view.fields);
      for (const [index, row] of parsed.rows.entries()) {
        if (!row || typeof row !== 'object' || Array.isArray(row)) {
          throw new Error(`Row ${index + 1} must be an object.`);
        }
        for (const [field, kind] of fields) {
          const value = Object.hasOwn(row, field) ? row[field] : undefined;
          if (kind === 'number' ? !Number.isFinite(value) : typeof value !== 'string' || !value.trim()) {
            throw new Error(`Row ${index + 1} needs a ${kind === 'number' ? 'numeric' : 'text'} value for ${field}.`);
          }
        }
      }
      if (attempt !== loading) return;
      local = parsed;
      filename = file.name;
      choice = '';
      error = '';
    } catch (cause) {
      if (attempt === loading) error = cause.message;
    }
  }

  function metric(panel) {
    if (panel.aggregate === 'count') return visible.length;
    const sum = visible.reduce((value, row) => value + row[panel.value], 0);
    return panel.aggregate === 'average' ? sum / visible.length : sum;
  }

  function points(panel) {
    const groups = new Map();
    for (const row of visible) {
      const name = row[panel.category];
      groups.set(name, (groups.get(name) ?? 0) + row[panel.value]);
    }
    return [...groups].map(([name, amount]) => ({ name, amount }));
  }
</script>

<svelte:window onwakefold-dashboard={apply} />

<div class="mx-auto flex max-w-5xl flex-col gap-5 p-5 sm:p-7" data-testid="dashboard-viewer">
  {#if view}
    <header class="flex flex-wrap items-end justify-between gap-4">
      <div class="min-w-0">
        <h1 class="text-2xl font-semibold tracking-tight break-words">{view.title}</h1>
        {#if input}
          <p class="mt-1 text-sm text-muted-foreground" role="status">
            {filename ? `${filename} · ` : ''}{number.format(rows.length)} {rows.length === 1 ? 'row' : 'rows'}
          </p>
        {/if}
      </div>
      {#if !current.live}
        <label class="cursor-pointer rounded-lg border border-input px-3 py-2 text-sm font-medium hover:bg-card focus-within:ring-2 focus-within:ring-ring">
          Choose data file
          <input class="sr-only" type="file" accept=".json,application/json" onchange={choose} />
        </label>
      {/if}
    </header>

    {#if error}
      <p role="alert" class="rounded-lg border border-destructive/40 bg-destructive/10 px-3 py-2 text-sm text-destructive">{error}</p>
    {/if}
    {#if view.filter && input && categories.length > 0}
      <div class="flex flex-wrap items-center gap-2">
        <label for="category-filter" class="text-sm text-muted-foreground">{view.filter.label}</label>
        <NativeSelect id="category-filter" bind:value={choice} class="max-w-full">
          <NativeSelectOption value="">All</NativeSelectOption>
          {#each categories as category (category)}
            <NativeSelectOption value={category}>{category}</NativeSelectOption>
          {/each}
        </NativeSelect>
      </div>
    {/if}
    {#if !input}
      <p class="text-sm text-muted-foreground" role="status">
        {current.live ? 'Waiting for input data…' : 'Select an input.json file to view the data.'}
      </p>
    {:else if visible.length === 0}
      <p class="text-sm text-muted-foreground" role="status">No rows to display.</p>
    {/if}
    {#if view.panels.length === 0 && current.live}
      <p class="text-sm text-muted-foreground" role="status">The dashboard layout is being built…</p>
    {/if}

    <div class="grid gap-3 sm:grid-cols-2">
      {#each view.panels as panel (panel.id)}
        <Card.Root class={panel.type === 'metric' ? '' : 'sm:col-span-2'}>
          <Card.Header><Card.Title><h2 class="text-base font-medium">{panel.label}</h2></Card.Title></Card.Header>
          <Card.Content>
            {#if !input}
              <Skeleton class={panel.type === 'metric' ? 'h-8 w-24' : 'h-28 w-full'} />
            {:else if visible.length > 0}
              {#if panel.type === 'metric'}
                <output class="text-3xl font-semibold tabular-nums text-primary">{number.format(metric(panel))}</output>
              {:else}
                {@const data = points(panel)}
                <div class="min-w-0 text-muted-foreground" aria-label={panel.label} role="img" data-testid="dashboard-chart">
                  {#if panel.type === 'bar'}
                    <BarChart {data} x="name" y="amount" height={230} tooltipContext={false} />
                  {:else}
                    <LineChart {data} x="name" y="amount" xScale={categoricalScale.copy()} height={230} tooltipContext={false} />
                  {/if}
                </div>
              {/if}
            {/if}
          </Card.Content>
        </Card.Root>
      {/each}
    </div>
  {/if}
</div>
