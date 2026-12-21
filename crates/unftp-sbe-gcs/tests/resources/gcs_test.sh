#!/bin/sh
# Runs fake-gcs-server for manual use, for instance with examples/gcs.rs. The integration tests start
# their own containers. This one has a fixed name and port so that the example and `gcs_term.sh` can
# find it.

# The server creates a bucket for each directory in `/data`, so make one before starting it.
docker run --rm --name fake-gcs -p 127.0.0.1:9081:9081 -it --entrypoint sh fsouza/fake-gcs-server:1.42.2 -c \
    'mkdir -p /data/test-bucket && exec fake-gcs-server -data /data -scheme http -port 9081'

# keep in mind that fake-gcs writes data under `/storage`; it never pollutes `/data`!
# use `gcs_term.sh` to check out current contents (or use curl)
