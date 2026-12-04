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

Strong requires an e-mailed verification code (MFA) for every password login.
So the sync never logs in with your password. It refreshes tokens stored in `STRONG_TOKEN_FILE` (default `strong-tokens.json`, in Docker `/usr/strong-sync-service/strong-tokens.json`), and fails with a hint to log in again if they are missing or rejected.

Create the tokens once with `strong-sync-service login` (in Docker: `docker exec -it <container> strong-sync-service login`):

1. It logs in with `STRONG_USER`/`STRONG_PASS`, which makes Strong e-mail you a code, and prints a link.
2. Open the link in a **desktop** browser (on the phone the Strong app would intercept and use up the result), with the developer tools open (F12, Network tab, "Preserve log").
3. Enter the code from the e-mail on the page.
4. The page then redirects to `strongapp://mfa-redirect?challenge=…&token=…`, which the browser can't open. Copy that link from the Network tab, the console or the address bar and paste it into the terminal.

Only one place should use a token file. Refresh tokens appear to be single-use, so two copies would invalidate each other.

### Alternatively: Use Docker Compose to run the service:

1. Make sure you have Docker and Docker Compose installed.
2. Create a `.env` file in the root directory with the same content as above.
3. Start the service with `docker compose up -d`.
