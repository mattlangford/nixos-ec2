const form = document.querySelector("#rsvp-form");
const status = document.querySelector("#status");
const list = document.querySelector("#guest-list");

async function refresh() {
  const res = await fetch("/api/rsvps");
  const guests = await res.json();
  list.replaceChildren(
    ...guests.map((guest) => {
      const li = document.createElement("li");
      li.textContent = `${guest.name} — ${guest.attending ? "yes" : "no"}`;
      return li;
    }),
  );
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const data = new FormData(form);
  status.textContent = "Sending…";
  await fetch("/api/rsvp", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      name: data.get("name"),
      attending: data.get("attending") === "on",
    }),
  });
  status.textContent = "Thanks!";
  form.reset();
  refresh();
});

refresh();
