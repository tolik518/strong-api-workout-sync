# Strong App Workout Sync

This is a Rust-based service to fetch workouts from the [Strong App](https://www.strong.app/) (available for [Apple](https://apps.apple.com/us/app/strong-workout-tracker-gym-log/id464254577) and [Android](https://play.google.com/store/apps/details?id=io.strongapp.strong)) and store them in a ClickHouse database.


The URL to the API backend is not provided here, for now, because it's not entirely public and because of possible legal implications.

If using docker-compose, the service will run 18:00, 18:30, 19:00, 19:30, 20:00 and 20:30, but you can change this in the `Dockerfile`.

![heatmap](https://r0.fyi/strong?style=dark)

## Why?

So you can do fun stuff with your workout data, like doing silly grafana dashboards.
For example, you can use the [Grafana Clickhouse plugin](https://grafana.com/grafana/plugins/grafana-clickhouse-datasource/) to visualize your workout data.

You can make heatmaps, like the one you have on github, or you can make a dashboard that shows your progress over time, or you can make a dashboard that shows your workout history.

![heatmap](./.github/heatmap.png)
You can find the Grafana JSON for the [heatmap](./examples/grafana/heatmap.json) and for the [excercises per week](./examples/grafana/excercises-per-week.json) in the [examples](./examples/grafana) folder.


## How to use

0. Have your ClickHouse database ready and running
1. Clone this repo
2. Create `.env` file in the root directory with the following content:
    ```ini
    STRONG_BACKEND=https://strong_backend_url.com
    
    STRONG_USER=your_strong_user
    STRONG_PASS=your_strong_pass

    CLICKHOUSE_URL=http://clickhouse-server:8123
    CLICKHOUSE_USER=default
    CLICKHOUSE_PASS=
    CLICKHOUSE_DATABASE=workouts
    CLICKHOUSE_TABLE=workout_sets

    # Optional, see "Authentication / MFA" below
    # STRONG_TOKEN_FILE=strong-tokens.json
    ```
3. Log in once (MFA, see below) with `cargo run -- login`
4. Run with `cargo run`

### Authentication / MFA

Strong e-mails a 6-digit verification code (MFA) for password logins from unknown devices.
The service therefore keeps its session in `STRONG_TOKEN_FILE` (default `strong-tokens.json`, in Docker `/usr/strong-sync-service/strong-tokens.json`):

- **Once:** `strong-sync-service login` (in Docker: `docker exec -it strong-sync-service strong-sync-service login`) logs in with `STRONG_USER`/`STRONG_PASS`, asks for the code from the e-mail and saves the tokens and the now trusted device id.
- **Every run:** the stored tokens are refreshed. If that fails, the service logs in with the password and the trusted device id, which doesn't need MFA.
- **If Strong asks for MFA again** (device no longer trusted), that run fails, and password logins pause until you run `login` again, so you get at most one e-mail.

Only one place should use a token file. Refresh tokens are single-use, so two copies invalidate each other.

### Alternatively: Use Docker Compose to run the service:

1. Make sure you have Docker and Docker Compose installed.
2. Create a `.env` file in the root directory with the same content as above.
3. Start the service with `docker compose up -d`.

### Deployment

`scripts/deploy.sh` deploys a branch, tag or commit to the server, the same way the `Test and Deploy` workflow does:

```sh
SSH_TARGET=root@example.com SSH_PATH=/root/services/strong-api-workout-fetch \
  scripts/deploy.sh <ref> [--token-file strong-tokens.json] [--run]
```

It checks out the ref on the server, builds the image, replaces the `strong-sync-service` container and leaves ClickHouse untouched.
`--token-file` uploads a session from `strong-sync-service login`, and `--run` runs the sync once afterwards.
