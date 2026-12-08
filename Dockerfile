# Runtime image. The binaries are static (musl), built by CI (see .github/workflows/publish.yml)
# and staged under dist/ for the architecture being built; this file only packages them.
# distroless/static carries CA certificates, tzdata and nothing else.
FROM gcr.io/distroless/static-debian13:nonroot
COPY dist/truenas-operator /usr/local/bin/truenas-operator
COPY dist/truenasctl /usr/local/bin/truenasctl
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/truenas-operator"]
CMD ["run"]
