# Load .env, so DATABASE_URL reaches cargo test and the server.
set dotenv-load := true


# List the recipes
default:
    @just --list

# Start the database, then build and run the server
dev: db
    cargo run

# Start the development database and wait until it accepts connections
db:
    docker compose up -d --wait db

# Open a psql shell on the development database
psql:
    docker compose exec db psql -U officia officia

# Stop the database (data is kept)
stop:
    docker compose stop

# Delete the database and its data; the next `just dev` starts empty
reset:
    docker compose down -v

# Format, lint and test
check:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test

# Rebuild web/common/codemirror.js, the script editor's editor (needs Node)
codemirror:
    cd tools/codemirror && npm ci && npm run build
