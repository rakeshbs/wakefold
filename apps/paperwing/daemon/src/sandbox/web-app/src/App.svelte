<script>
  import Card from './ui/card.svelte'

  const storageKey = 'tasks'
  const initialTasks = [
    { id: 'scope', title: 'Write the project brief', done: true },
    { id: 'review', title: 'Schedule the design review', done: false },
    { id: 'feedback', title: 'Collect feedback', done: false },
  ]
  const filters = ['All', 'Open', 'Done']

  let tasks = $state(readTasks())
  let title = $state('')
  let filter = $state('All')
  let editing = $state(null)
  let editTitle = $state('')
  let done = $derived(tasks.filter((task) => task.done).length)
  let visible = $derived(tasks.filter((task) => filter === 'All' || task.done === (filter === 'Done')))

  function readTasks() {
    try {
      const stored = JSON.parse(localStorage.getItem(storageKey))
      return Array.isArray(stored) ? stored : initialTasks
    } catch {
      return initialTasks
    }
  }

  function save(next) {
    tasks = next
    localStorage.setItem(storageKey, JSON.stringify(next))
  }

  function add(event) {
    event.preventDefault()
    const name = title.trim()
    if (!name) return
    save([...tasks, { id: crypto.randomUUID(), title: name, done: false }])
    title = ''
    if (filter === 'Done') filter = 'Open'
  }

  function update(id, change) {
    save(tasks.map((task) => task.id === id ? { ...task, ...change } : task))
  }

  function edit(event, id) {
    event.preventDefault()
    const name = editTitle.trim()
    if (!name) return
    update(id, { title: name })
    editing = null
  }
</script>

<main>
  <header>
    <h1>Task tracker</h1>
    <p aria-live="polite">{done} of {tasks.length} done</p>
  </header>

  <Card class="task-card">
    <form class="add-form" onsubmit={add}>
      <input aria-label="New task" placeholder="Add a task…" bind:value={title} required />
      <button class="primary" disabled={!title.trim()}>Add task</button>
    </form>

    <nav aria-label="Filter tasks">
      {#each filters as item}
        <button aria-pressed={filter === item} onclick={() => filter = item}>{item}</button>
      {/each}
    </nav>

    {#if visible.length === 0}
      <p class="empty">No {filter === 'All' ? '' : filter.toLowerCase() + ' '}tasks.</p>
    {:else}
      <ul>
        {#each visible as task (task.id)}
          <li>
            <input
              type="checkbox"
              aria-label={task.title}
              checked={task.done}
              onchange={(event) => update(task.id, { done: event.currentTarget.checked })}
            />
            {#if editing === task.id}
              <form class="edit-form" onsubmit={(event) => edit(event, task.id)}>
                <input aria-label="Edit task" bind:value={editTitle} required />
                <button class="primary" disabled={!editTitle.trim()}>Save</button>
                <button type="button" onclick={() => editing = null}>Cancel</button>
              </form>
            {:else}
              <span class:complete={task.done}>{task.title}</span>
              <button aria-label={'Edit ' + task.title} onclick={() => {
                editing = task.id
                editTitle = task.title
              }}>Edit</button>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  </Card>
</main>
