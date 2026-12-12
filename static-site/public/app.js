const els = {
  days: document.getElementById("days"),
  hours: document.getElementById("hours"),
  minutes: document.getElementById("minutes"),
  seconds: document.getElementById("seconds"),
};

function nextUnlock() {
  const now = new Date();
  const target = new Date(
    Date.UTC(
      now.getUTCFullYear(),
      now.getUTCMonth(),
      now.getUTCDate(),
      0,
      0,
      0,
      0
    )
  );

  // Monday = 1. Walk forward to the next Monday 00:00 UTC.
  const day = target.getUTCDay();
  let add = (1 - day + 7) % 7;
  if (add === 0) add = 7;
  target.setUTCDate(target.getUTCDate() + add);
  return target;
}

let unlockAt = nextUnlock();

function pad(n) {
  return String(n).padStart(2, "0");
}

function tick() {
  const diff = unlockAt.getTime() - Date.now();

  if (diff <= 0) {
    unlockAt = nextUnlock();
    return;
  }

  const s = Math.floor(diff / 1000);
  els.days.textContent = Math.floor(s / 86400);
  els.hours.textContent = pad(Math.floor((s % 86400) / 3600));
  els.minutes.textContent = pad(Math.floor((s % 3600) / 60));
  els.seconds.textContent = pad(s % 60);
}

tick();
setInterval(tick, 1000);
