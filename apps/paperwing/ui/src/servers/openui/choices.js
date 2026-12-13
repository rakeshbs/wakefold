(() => {
  const { React } = window.__OpenUI;
  const { library } = window.PaperwingCharts;
  const { createElement: h, cloneElement, useContext, useEffect, useRef } = React;
  const ChoiceActions = React.createContext(null);
  const empty = () => ({ variables: {}, tabs: {}, sliders: {} });
  const hasChoices = choices =>
    Object.values(choices).some(group => Object.keys(group).length > 0);

  function scenarioInitialState(program, saved) {
    const values = {};
    // Accept saved literals that still belong to the authored choices.
    const action = /@Set\(\s*(\$[A-Za-z_]\w*)\s*,\s*("(?:[^"\\]|\\.)*"|true|false|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)\s*\)/g;
    for (const [, key, literal] of program.matchAll(action)) {
      try {
        if (saved[key] === JSON.parse(literal)) values[key] = saved[key];
      } catch {
        // A partial expression has no stable saved value.
      }
    }
    return Object.keys(values).length ? values : undefined;
  }

  // Read discrete scenario controls from the authored card. The renderer state
  // can also contain unsubmitted free text, which does not belong in a chart question.
  function chartChoices(root, state, defaults, choices) {
    const result = new Map();
    function visit(node) {
      if (!node || typeof node !== "object") return;
      if (node.k === "Comp" && node.name === "Set") {
        const [target, option] = node.args ?? [];
        const key = target?.n;
        const value = state[key];
        if (target?.k === "StateRef" && ["Str", "Num", "Bool"].includes(option?.k)
            && (value === option.v || value === defaults[key]) && ["string", "number", "boolean"].includes(typeof value)) {
          result.set(key, String(value));
        }
      }
      if (node.typeName === "Select" || node.typeName === "Slider") {
        const props = node.props;
        const key = node.statementId || props.name;
        const binding = props.value?.k === "StateRef" ? props.value.n : undefined;
        if (node.typeName === "Select") {
          const selected = binding ? state[binding] : choices.selects?.[key];
          const option = props.items?.find(item => item.props?.value === selected);
          if (option) result.set(binding || props.name, option.props.label || selected);
        } else {
          const values = binding ? state[binding] : choices.sliders[key] ?? props.defaultValue;
          if (compatibleSliderValues(values, props)) result.set(binding || props.name, values.join(", "));
        }
      }
      for (const child of Object.values(node)) visit(child);
    }
    visit(root);
    return [...result].map(([key, value]) => key.replace(/^\$/, "") + " = " + value);
  }

  function scenarioValues(steps) {
    if (!steps?.length || steps.some(step => step.type !== "set")) return {};
    return Object.fromEntries(steps.flatMap(({ target, valueAST }) => {
      const value = valueAST?.v;
      return typeof target === "string" && /^\$[A-Za-z_]\w*$/.test(target) &&
        ["Str", "Num", "Bool"].includes(valueAST?.k) &&
        (typeof value === "string" || typeof value === "boolean" || Number.isFinite(value))
        ? [[target, value]] : [];
    }));
  }

  function rememberButton(original) {
    return function RememberedButton(args) {
      const settings = useContext(ChoiceActions);
      const button = original(args);
      if (settings?.streaming || !settings || !button) return button;
      const values = scenarioValues(args.props.action?.steps);
      if (!Object.keys(values).length) return button;
      return cloneElement(button, {
        onClick: (...event) => {
          button.props.onClick?.(...event);
          settings.remember("variables", values);
        },
      });
    };
  }

  function rememberTab(original) {
    return function RememberedTabs(args) {
      const settings = useContext(ChoiceActions);
      const tabs = original(args);
      const key = args.statementId;
      if (!tabs || !key || !settings || settings.streaming) return tabs;
      const valid = value => typeof value === "string" &&
        args.props.items?.some(item => item?.props?.value === value);
      const selected = settings.choices.tabs[key];
      return cloneElement(tabs, {
        value: valid(selected) ? selected : tabs.props.value,
        onValueChange: value => {
          tabs.props.onValueChange?.(value);
          if (valid(value)) settings.remember("tabs", { [key]: value });
        },
      });
    };
  }

  function openSectionsByDefault(original) {
    return function OpenSections(args) {
      const [closed, setClosed] = React.useState(() => new Set());
      const block = original(args);
      if (!block || args.props.isFoldable === false) return block;

      // Retain the renderer's accordion and remember only explicit collapses.
      // Sections arriving later in the stream therefore start open as well.
      const ids = React.Children.map(block.props.children, item => item.props.value);
      return cloneElement(block, {
        value: ids.filter(id => !closed.has(id)),
        onValueChange: open => {
          const visible = new Set(open);
          setClosed(previous => {
            const next = new Set(previous);
            for (const id of ids) {
              if (visible.has(id)) next.delete(id);
              else next.add(id);
            }
            return next;
          });
        },
      });
    };
  }

  function rememberSelect(original) {
    return function RememberedSelect(args) {
      const settings = useContext(ChoiceActions);
      const select = original(args);
      const key = args.statementId || args.props.name;
      const valid = value => typeof value === "string" && args.props.items?.some(item => item?.props?.value === value);
      const saved = settings?.initial.selects?.[key];
      const restore = !settings?.streaming && valid(saved);
      const applied = useRef(false);
      const change = useRef(null);
      change.current = select?.props.onValueChange;
      useEffect(() => {
        if (!restore || applied.current) return;
        const frame = requestAnimationFrame(() => {
          if (!applied.current) change.current?.(saved);
          applied.current = true;
        });
        return () => cancelAnimationFrame(frame);
      }, [restore, saved]);
      if (!select || !key || !settings || settings.streaming) return select;
      return cloneElement(select, {
        onValueChange: value => {
          applied.current = true;
          select.props.onValueChange?.(value);
          if (valid(value)) settings.remember("selects", { [key]: value });
        },
      });
    };
  }

  function compatibleSliderValues(values, props) {
    const count = props.defaultValue?.length || 1;
    const step = props.step ?? 1;
    return Array.isArray(values) && values.length === count &&
      values.every(value => Number.isFinite(value) && value >= props.min && value <= props.max &&
        (Math.abs((value - props.min) / step - Math.round((value - props.min) / step)) < 0.00001 ||
          value === props.max));
  }

  function rememberSlider(original) {
    return function RememberedSlider(args) {
      const settings = useContext(ChoiceActions);
      const slider = original(args);
      const key = args.statementId || args.props.name;
      const saved = settings?.initial.sliders[key];
      const initial = !settings?.streaming && compatibleSliderValues(saved, args.props) ? saved : undefined;
      const restored = useRef(false);
      const commit = useRef(null);
      commit.current = slider?.props.onValueCommit;
      useEffect(() => {
        if (restored.current || !initial) return;
        // The renderer establishes bound variables after mounting the control.
        const frame = requestAnimationFrame(() => {
          restored.current = true;
          commit.current?.(initial);
        });
        return () => cancelAnimationFrame(frame);
      }, [initial]);
      if (!slider || !key || !settings || settings.streaming) return slider;
      return cloneElement(slider, {
        defaultValue: initial ?? slider.props.defaultValue,
        onValueCommit: values => {
          restored.current = true;
          slider.props.onValueCommit?.(values);
          if (compatibleSliderValues(values, args.props)) settings.remember("sliders", { [key]: values });
        },
      });
    };
  }

  const components = { ...library.components };
  for (const [name, enhance] of [
    ["Button", rememberButton],
    ["Tabs", rememberTab],
    ["Slider", rememberSlider],
    ["Select", rememberSelect],
    ["SectionBlock", openSectionsByDefault],
  ]) {
    const component = components[name];
    if (component) components[name] = { ...component, component: enhance(component.component) };
  }
  window.PaperwingChoices = { ChoiceActions, empty, hasChoices, scenarioInitialState, chartChoices, library: { ...library, components } };
})();
