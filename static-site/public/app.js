const button = document.getElementById("ping");
const out = document.getElementById("out");
const clock = document.getElementById("clock");

let pings = 0;

button.addEventListener("click", () => {
  pings += 1;
  out.textContent = `pong (${pings})`;
});

function tick() {
  clock.textContent = new Date().toLocaleString();
}

tick();
setInterval(tick, 1000);
