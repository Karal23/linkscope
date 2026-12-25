'use strict';

const form = document.querySelector('#login-form');
form.addEventListener('submit', async (event) => {
  event.preventDefault();
  const error = document.querySelector('#login-error');
  const button = form.querySelector('button');
  const data = Object.fromEntries(new FormData(form));
  button.disabled = true;
  error.hidden = true;
  try {
    const response = await fetch('/api/v1/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(data),
    });
    if (!response.ok) {
      error.textContent = response.status === 429 ? 'Too many attempts. Try again later.'
        : response.status === 401 ? 'Incorrect username or password.'
        : 'Sign-in failed. Try again.';
      error.hidden = false;
      return;
    }
    const admin = data.role === 'admin' && new URLSearchParams(location.search).get('next') === 'admin';
    location.replace(admin ? '/admin' : '/');
  } catch {
    error.textContent = "Can't reach the server.";
    error.hidden = false;
  } finally {
    button.disabled = false;
  }
});
