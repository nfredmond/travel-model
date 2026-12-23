// Keep a working map and its legend together until a new image has loaded.
// A failed or late request must never label the wrong period.
const map = document.querySelector("#traffic");
const periods = document.querySelector("#periods");
const key = document.querySelector("#key");
const message = document.querySelector("#map-status");
const problem = document.querySelector("#map-error");
const scales = {
  daily_volume: ["weekday", "1,500", "5,000", "10,000+"],
  volume_AM: ["morning peak period", "300", "1,000", "2,000+"],
  volume_PM: ["afternoon peak period", "300", "1,000", "2,000+"],
};
let generation = 0;

function showPeriod() {
  const requested = ++generation;
  const period = periods.querySelector("input:checked").value;
  const [name, ...limits] = scales[period];
  const next = new Image();
  map.closest("figure").setAttribute("aria-busy", "true");
  message.textContent = "Loading " + name + " map.";
  next.onload = () => {
    if (requested !== generation) return;
    map.src = next.src;
    map.alt = "Estimated vehicles per " + name + " near Montpelier and Barre, Vermont. Higher volumes follow Interstate 89 and the corridor between the two cities.";
    document.querySelector("#units").textContent = "Vehicles per " + name;
    key.querySelectorAll(".ticks span").forEach((tick, i) => {
      tick.textContent = i ? limits[i - 1] : ">0";
    });
    if (problem.contains(document.activeElement)) periods.querySelector("input:checked").focus();
    problem.hidden = true;
    key.hidden = false;
    map.style.visibility = "";
    map.closest("figure").setAttribute("aria-busy", "false");
    message.textContent = "Uncalibrated " + name + " traffic. Volume classes begin above zero and at " + limits.join(", ").replace("+", " or more") + " vehicles.";
  };
  next.onerror = () => {
    if (requested !== generation) return;
    map.style.visibility = "hidden";
    key.hidden = true;
    problem.hidden = false;
    map.closest("figure").setAttribute("aria-busy", "false");
    message.textContent = "Could not load the " + name + " map. Choose a different period or retry.";
  };
  next.src = period + ".webp";
}

periods.addEventListener("change", showPeriod);
problem.querySelector("button").addEventListener("click", showPeriod);
window.addEventListener("pageshow", event => {
  if (event.persisted) showPeriod();
});
periods.hidden = false;
showPeriod();
