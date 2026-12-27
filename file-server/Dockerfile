# syntax=docker/dockerfile:1.4
# Requires BuildKit (default in Docker 23+; on older versions prefix the
# build command with `DOCKER_BUILDKIT=1`). The `RUN --mount=type=cache`
# directives below are silently ignored without BuildKit.
# Test this Dockerfile build with:
# (from the polis root directory)
# docker build -t polis-file-server:dev -f file-server/Dockerfile .
# docker run --name file-server --env PORT=8080 -p 8080:8080 polis-file-server:dev

######################## POLIS CLIENT ADMIN ########################
#FROM client-base AS client-admin # <- switch back to basing on client admin once we upgrade other clients
FROM docker.io/node:24.22.1-alpine AS client-admin
RUN apk add --no-cache 'ca-certificates>=20261020-r0'

# Set default NODE_ENV to production unless overridden at build time with --build-arg NODE_ENV=development
ARG NODE_ENV
ENV NODE_ENV=${NODE_ENV:-production}

WORKDIR /app
RUN apk add --no-cache python3


COPY client-admin/package*.json ./

RUN npm config set fetch-retries 5 && \
    npm config set fetch-retry-mintimeout 20000 && \
    npm config set fetch-retry-maxtimeout 120000
RUN --mount=type=cache,target=/root/.npm npm ci --ignore-scripts --production=false

COPY client-admin/. .

ARG GIT_HASH=unknown
ARG POLIS_BUILD_DISTANCE=unknown
ARG POLIS_BUILD_TAG
ARG POLIS_BUILD_SOURCE=unverified-archive
ENV GIT_HASH=$GIT_HASH POLIS_BUILD_DISTANCE=$POLIS_BUILD_DISTANCE POLIS_BUILD_TAG=$POLIS_BUILD_TAG POLIS_BUILD_SOURCE=$POLIS_BUILD_SOURCE
COPY VERSION VERSION_STABLE_COMMIT /
COPY scripts/build_identity.py scripts/build-identity.cjs scripts/client-error-prelude.cjs scripts/polis2-signup.cjs /scripts/

ARG ADMIN_UIDS
ARG AUTH_AUDIENCE
ARG AUTH_CLIENT_ID
ARG AUTH_ISSUER
ARG AUTH_NAMESPACE
ARG POLIS2_SIGNUP_URL
ENV ADMIN_UIDS=${ADMIN_UIDS}
ENV AUTH_AUDIENCE=${AUTH_AUDIENCE}
ENV AUTH_CLIENT_ID=${AUTH_CLIENT_ID}
ENV AUTH_ISSUER=${AUTH_ISSUER}
ENV AUTH_NAMESPACE=${AUTH_NAMESPACE}
ENV POLIS2_SIGNUP_URL=${POLIS2_SIGNUP_URL}

RUN npm run build:prod



##################### POLIS CLIENT PARTICIPATION #####################
FROM docker.io/node:24.22.1-alpine AS client-participation
RUN apk add --no-cache 'ca-certificates>=20261020-r0'

ARG EMBED_SERVICE_HOSTNAME
ARG GA_TRACKING_ID
ARG OIDC_CACHE_KEY_PREFIX
ARG OIDC_CACHE_KEY_ID_TOKEN_SUFFIX
ENV EMBED_SERVICE_HOSTNAME=${EMBED_SERVICE_HOSTNAME}
ENV GA_TRACKING_ID=${GA_TRACKING_ID}
ENV OIDC_CACHE_KEY_PREFIX=${OIDC_CACHE_KEY_PREFIX}
ENV OIDC_CACHE_KEY_ID_TOKEN_SUFFIX=${OIDC_CACHE_KEY_ID_TOKEN_SUFFIX}

# Set default NODE_ENV to production unless overridden at build time with --build-arg NODE_ENV=development
ARG NODE_ENV
ENV NODE_ENV=${NODE_ENV:-production}

WORKDIR /app
RUN apk add --no-cache python3


COPY client-participation/package*.json ./

RUN npm config set fetch-retries 5 && \
    npm config set fetch-retry-mintimeout 20000 && \
    npm config set fetch-retry-maxtimeout 120000
RUN --mount=type=cache,target=/root/.npm npm ci --ignore-scripts --production=false

COPY client-participation/. .

ARG GIT_HASH=unknown
ARG POLIS_BUILD_DISTANCE=unknown
ARG POLIS_BUILD_TAG
ARG POLIS_BUILD_SOURCE=unverified-archive
ENV GIT_HASH=$GIT_HASH POLIS_BUILD_DISTANCE=$POLIS_BUILD_DISTANCE POLIS_BUILD_TAG=$POLIS_BUILD_TAG POLIS_BUILD_SOURCE=$POLIS_BUILD_SOURCE
COPY VERSION VERSION_STABLE_COMMIT /
COPY scripts/build_identity.py scripts/build-identity.cjs scripts/client-error-prelude.cjs /scripts/

RUN npm run build:prod



######################## POLIS CLIENT REPORT ########################
# FROM client-base AS client-report
FROM docker.io/node:24.22.1-alpine AS client-report
RUN apk add --no-cache 'ca-certificates>=20261020-r0'

# Set default NODE_ENV to production unless overridden at build time with --build-arg NODE_ENV=development
ARG NODE_ENV
ENV NODE_ENV=${NODE_ENV:-production}

WORKDIR /app
RUN apk add --no-cache python3


RUN apk add git

COPY client-report/package*.json ./

RUN npm config set fetch-retries 5 && \
    npm config set fetch-retry-mintimeout 20000 && \
    npm config set fetch-retry-maxtimeout 120000
RUN --mount=type=cache,target=/root/.npm npm ci --ignore-scripts --production=false

COPY client-report/. .

ARG GIT_HASH=unknown
ARG POLIS_BUILD_DISTANCE=unknown
ARG POLIS_BUILD_TAG
ARG POLIS_BUILD_SOURCE=unverified-archive
ENV GIT_HASH=$GIT_HASH POLIS_BUILD_DISTANCE=$POLIS_BUILD_DISTANCE POLIS_BUILD_TAG=$POLIS_BUILD_TAG POLIS_BUILD_SOURCE=$POLIS_BUILD_SOURCE
COPY VERSION VERSION_STABLE_COMMIT /
COPY scripts/build_identity.py scripts/build-identity.cjs scripts/client-error-prelude.cjs scripts/polis2-signup.cjs /scripts/
# The admin console's sign-up texts: the report's link to that screen is derived from them.
COPY client-admin/src/strings/polis2Signup.js /client-admin/src/strings/

ARG AUTH_AUDIENCE
ARG AUTH_NAMESPACE
ARG AUTH_CLIENT_ID
ARG AUTH_ISSUER
ARG DD_APPLICATION_ID
ARG DD_CLIENT_TOKEN
ARG DD_SITE
ARG POLIS2_SIGNUP_URL
ARG SERVICE_URL
ENV AUTH_AUDIENCE=${AUTH_AUDIENCE}
ENV AUTH_CLIENT_ID=${AUTH_CLIENT_ID}
ENV AUTH_NAMESPACE=${AUTH_NAMESPACE}
ENV AUTH_ISSUER=${AUTH_ISSUER}
ENV DD_APPLICATION_ID=${DD_APPLICATION_ID}
ENV DD_CLIENT_TOKEN=${DD_CLIENT_TOKEN}
ENV DD_SITE=${DD_SITE}
ENV POLIS2_SIGNUP_URL=${POLIS2_SIGNUP_URL}
ENV SERVICE_URL=${SERVICE_URL}

RUN npm run build:prod



###################### POLIS TOPIC MAP PAGE ########################
# /topicsVizReport/<report id>: the topic map as one static page, built with
# Solid around client-topic-map (used as it is) into /static/topic-map/.
FROM docker.io/node:24.22.1-alpine AS client-topic-map-embed
RUN apk add --no-cache 'ca-certificates>=20261020-r0'

WORKDIR /app/client-topic-map-embed

COPY client-topic-map-embed/package*.json ./

RUN npm config set fetch-retries 5 && \
    npm config set fetch-retry-mintimeout 20000 && \
    npm config set fetch-retry-maxtimeout 120000
RUN --mount=type=cache,target=/root/.npm npm ci --ignore-scripts

COPY client-topic-map/ /app/client-topic-map/
# The client error reporter the page installs inline, as every client does.
COPY scripts/client-error-prelude.cjs /app/scripts/
COPY client-report/src/util/clientErrorReporter.js /app/client-report/src/util/
COPY client-topic-map-embed/. .

ARG GIT_HASH=unknown
ENV GIT_HASH=$GIT_HASH
RUN npm test && npm run build



###################### POLIS TOPIC REPORT PAGE #####################
# /report_polis2_beta/<report id>: the topic report as one static page, its own
# script and sheet and no library, built into /static/topic-report/.
FROM docker.io/node:24.22.1-alpine AS client-topic-report
RUN apk add --no-cache 'ca-certificates>=20261020-r0'

WORKDIR /app/client-topic-report

COPY client-topic-report/package*.json ./

RUN npm config set fetch-retries 5 && \
    npm config set fetch-retry-mintimeout 20000 && \
    npm config set fetch-retry-maxtimeout 120000
RUN --mount=type=cache,target=/root/.npm npm ci --ignore-scripts

# The client error reporter the page installs inline, as every client does.
COPY scripts/client-error-prelude.cjs /app/scripts/
COPY client-report/src/util/clientErrorReporter.js /app/client-report/src/util/
COPY client-topic-report/. .

ARG GIT_HASH=unknown
ENV GIT_HASH=$GIT_HASH
RUN npm run build



############################ FILE SERVER ############################
FROM docker.io/node:24.22.1-alpine
RUN apk add --no-cache 'ca-certificates>=20261020-r0'

# Set default NODE_ENV to production unless overridden at build time with --build-arg NODE_ENV=development
ARG NODE_ENV
ENV NODE_ENV=${NODE_ENV:-production}

WORKDIR /app

COPY file-server/package*.json ./

RUN npm config set fetch-retries 5 && \
    npm config set fetch-retry-mintimeout 20000 && \
    npm config set fetch-retry-maxtimeout 120000
RUN --mount=type=cache,target=/root/.npm npm ci --ignore-scripts

COPY file-server/. .

# use the multi-stage builds above to copy out the resources
RUN mkdir /app/build
COPY --from=client-admin          /app/build/       /app/build
COPY --from=client-participation  /app/dist/        /app/build
COPY --from=client-report         /app/dist/        /app/build
COPY --from=client-topic-map-embed /app/client-topic-map-embed/dist/ /app/build
COPY --from=client-topic-report   /app/client-topic-report/dist/ /app/build

EXPOSE 8080

CMD npm run serve