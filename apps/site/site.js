const map = document.querySelector("#traffic");
const periods = document.querySelector("#periods");
const thresholds = {
  daily_volume: ["weekday", "1,500", "5,000", "10,000+"],
  volume_AM: ["AM peak", "300", "1,000", "2,000+"],
  volume_PM: ["PM peak", "300", "1,000", "2,000+"]
};
function showPeriod() {
  const period = periods.querySelector("input:checked").value;
  const [name, ...limits] = thresholds[period];
  map.src = period + ".webp";
  map.alt = "Estimated vehicles per " + name + " on roads around Montpelier and Barre, Vermont. Uncalibrated.";
  document.querySelector("#units").textContent = "Vehicles per " + name + " · Uncalibrated";
  document.querySelectorAll(".ticks span").forEach((tick, i) => {
    tick.textContent = i ? limits[i-1] : ">0";
  });
}
periods.addEventListener("change", showPeriod);
window.addEventListener("pageshow", showPeriod);
periods.hidden = false;
