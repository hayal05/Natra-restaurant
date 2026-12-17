/**
 * Donut chart — an SVG ring built from stacked stroke-dasharray segments
 * (no charting library), with a legend and a center total. Used for the
 * dashboard's sales mix, where seeing each item's share of the whole
 * matters more than comparing exact bar lengths.
 *
 * @param {HTMLElement} container
 * @param {{
 *   items: { label: string, value: number }[],
 *   formatValue?: (value: number) => string,
 *   centerLabel?: string,
 *   centerValue?: string,
 *   centerCurrency?: string,  // small line above the value, e.g. "ETB"
 *   emptyMessage?: string,
 * }} opts
 */
const SEGMENT_TONES = ["navy", "sage", "rust", "amber", "navy-bright"];
const RADIUS = 15.9155; // circumference works out to a clean 100
const CIRCUMFERENCE = 2 * Math.PI * RADIUS;

export function renderDonutChart(
  container,
  { items, formatValue = (v) => String(v), centerLabel, centerValue, centerCurrency, emptyMessage = "Nothing to show yet." }
) {
  container.innerHTML = "";

  const total = items.reduce((sum, i) => sum + Math.max(i.value, 0), 0);

  if (!items.length || total <= 0) {
    const empty = document.createElement("div");
    empty.className = "table-empty";
    empty.textContent = emptyMessage;
    container.appendChild(empty);
    return;
  }

  const wrap = document.createElement("div");
  wrap.className = "donut-chart";

  const figure = document.createElement("div");
  figure.className = "donut-chart-figure";

  const svgNS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(svgNS, "svg");
  svg.setAttribute("viewBox", "0 0 36 36");

  const track = document.createElementNS(svgNS, "circle");
  track.setAttribute("cx", "18");
  track.setAttribute("cy", "18");
  track.setAttribute("r", String(RADIUS));
  track.setAttribute("class", "donut-chart-segment");
  track.style.stroke = "var(--color-paper-alt)";
  svg.appendChild(track);

  let offset = 0;
  items.forEach((item, i) => {
    const pct = Math.max(item.value, 0) / total;
    const dash = pct * CIRCUMFERENCE;
    const seg = document.createElementNS(svgNS, "circle");
    seg.setAttribute("cx", "18");
    seg.setAttribute("cy", "18");
    seg.setAttribute("r", String(RADIUS));
    seg.setAttribute("class", "donut-chart-segment");
    seg.style.stroke = `var(--color-${SEGMENT_TONES[i % SEGMENT_TONES.length]})`;
    seg.setAttribute("stroke-dasharray", `${dash} ${CIRCUMFERENCE - dash}`);
    seg.setAttribute("stroke-dashoffset", String(-offset));
    svg.appendChild(seg);
    offset += dash;
  });

  figure.appendChild(svg);

  if (centerValue) {
    const center = document.createElement("div");
    center.className = "donut-chart-center";
    // DOM calls: the value and label are text, never markup (P5-01).
    if (centerCurrency) {
      const currency = document.createElement("div");
      currency.className = "donut-chart-center-currency";
      currency.textContent = String(centerCurrency);
      center.appendChild(currency);
    }
    const value = document.createElement("div");
    value.className = "donut-chart-center-value";
    value.textContent = String(centerValue);
    // Keep very large totals inside the ring.
    if (String(centerValue).length > 9) value.style.fontSize = "var(--text-sm)";
    center.appendChild(value);
    if (centerLabel) {
      const label = document.createElement("div");
      label.className = "donut-chart-center-label";
      label.textContent = String(centerLabel);
      center.appendChild(label);
    }
    figure.appendChild(center);
  }

  wrap.appendChild(figure);

  const legend = document.createElement("div");
  legend.className = "donut-legend";
  items.forEach((item, i) => {
    const row = document.createElement("div");
    row.className = "donut-legend-item";
    const tone = SEGMENT_TONES[i % SEGMENT_TONES.length];
    const swatch = document.createElement("span");
    swatch.className = "donut-legend-swatch";
    swatch.style.background = `var(--color-${tone})`;
    const label = document.createElement("span");
    label.className = "donut-legend-label";
    label.title = String(item.label);
    label.textContent = String(item.label);
    const value = document.createElement("span");
    value.className = "donut-legend-value";
    value.textContent = String(formatValue(item.value));
    row.append(swatch, label, value);
    legend.appendChild(row);
  });
  wrap.appendChild(legend);

  container.appendChild(wrap);
}
