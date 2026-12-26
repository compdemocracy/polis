#!/bin/sh
# Prints the contract's line (/standin/contract-line.json) with the four ids
# of the request it was given in place of the contract's own, as the
# comparison program repeats a request's ids in its line.
request=/request/topic-compare-request.json
id() { sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p" "$request"; }
env=$(id env) job=$(id job_id) run=$(id run_id) attempt=$(id attempt_id)
exec sed -e "s|\"env\":\"[^\"]*\"|\"env\":\"$env\"|" \
  -e "s|\"job_id\":\"[^\"]*\"|\"job_id\":\"$job\"|" \
  -e "s|\"run_id\":\"[^\"]*\"|\"run_id\":\"$run\"|" \
  -e "s|\"attempt_id\":\"[^\"]*\"|\"attempt_id\":\"$attempt\"|" \
  /standin/contract-line.json
