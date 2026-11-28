#let report = json("report.json")
#let ink = rgb("#242d35")
#let accent = rgb("#28586b")
#let muted = rgb("#52616a")
#set document(title: report.title)
#set page(paper: "a4", margin: (x: 22mm, top: 21mm, bottom: 22mm), footer: context [
  #line(length: 100%, stroke: .4pt + rgb("#c9d0d3"))
  #align(right, text(size: 9pt, fill: muted, counter(page).display("1 / 1", both: true)))
])
#set text(font: "Libertinus Serif", size: 11.5pt, fill: ink, lang: "en")
#set par(leading: .65em)
#set heading(numbering: none)
#set block(spacing: .85em)
#show heading.where(level: 1): set text(size: 26pt, fill: ink)
#show heading.where(level: 2): set text(size: 16pt, fill: accent)
#heading(level: 1, report.title)

#for section in report.sections {
  if section.at("new_page", default: false) { pagebreak(weak: true) }
  heading(level: 2, section.heading)
  for b in section.blocks {
    if b.type == "paragraph" { par(b.text) }
    if b.type == "table" {
      v(.5em, weak: true)
      table(
        columns: range(b.headers.len()).map(i => {
          let lengths = (b.headers.at(i).len(), ..b.rows.map(r => r.at(i).len()))
          calc.sqrt(calc.clamp(calc.max(..lengths), 6, 90)) * 1fr
        }), align: left + horizon, inset: (x: 8pt, y: 6pt),
        stroke: none,
        fill: (_, y) => if y == 0 { accent } else if calc.odd(y) { rgb("#f1f4f5") },
        table.header(..b.headers.map(h => text(weight: "bold", size: 10pt, fill: white, h))),
        ..b.rows.flatten().map(v => text(size: 10.5pt, v)),
      )
    }
    if b.type == "bar_chart" {
      let maximum = calc.max(1e-9, ..b.items.map(item => item.value))
      v(.7em, weak: true)
      block(below: .6em, sticky: true, text(weight: "bold", b.caption))
      for item in b.items {
        grid(columns: (32%, 1fr, auto), gutter: 8pt, align: (left, left, right),
          text(size: 10pt, item.label),
          align(horizon, rect(width: 100% * item.value / maximum, height: 7pt,
            fill: accent, stroke: none)),
          text(size: 10pt, str(item.value)))
        v(4pt)
      }
    }
    if b.type == "image" {
      block(breakable: false, width: 100%)[
        #align(center, image(b.path, width: 100%, height: 60mm, fit: "contain"))
        #align(center, text(size: 9.5pt, fill: muted, b.caption))
      ]
    }
  }
}
