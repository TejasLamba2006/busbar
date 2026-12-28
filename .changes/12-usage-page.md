### feat: clearer Usage page and working proxy rotation

- The Usage breakdown has one row per API key. Open a key to see its providers, and a provider to see its models. Providers, accounts and endpoints open the same way.
- The table can be searched, sorted and exported as CSV. It shows failed requests and each row's share of the cost, and remembers your view.
- The Usage trend loads again on servers that use many model families, its areas stack correctly, and Costs draws costs.
- The totals show the full counts and refresh as soon as you return to the tab.
- An account set to a random or round-robin proxy works again. It answered 502, because the setting was taken for a proxy pool's name.
- Provider logos have no white corners on the dark theme, and the right logo shows while the page is still loading.
