import { mount } from 'svelte';
import Dashboard from './Dashboard.svelte';
import './app.css';

const state = JSON.parse(document.querySelector('#wakefold-state').textContent);
mount(Dashboard, { target: document.querySelector('#dashboard'), props: { initial: state } });
