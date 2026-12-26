### feat: Agentastic provider and FreePi update (Busbar 1.0.80)

- New provider Agentastic (`ast/<model>`, or a bare `agentastic:<model>`): sign in from the dashboard, 59 models with
  their context limits, reasoning effort up to `max`.
- A custom provider can no longer take the prefix `ast`, `agentastic` or `agentastic-ai`. An existing one keeps working.
- FreePi sign-in opens free-pi's browser approval page, falling back to the GitHub code; a refused or expired sign-in
  says so instead of waiting forever.
- FreePi has its current 36 models and their context sizes. A 409 "too many sessions" is now reported as is: your other
  FreePi sessions are no longer closed for you.
