### fix: faster usage by API key

- The Usage page's table of API keys loads in about a third of a second instead of 8 on a database with 600,000 requests, also for "All".
- The first start on an existing database prepares the numbers in the background. Until that is done, the table loads as slowly as before. The same happens after a provider's id changes.
