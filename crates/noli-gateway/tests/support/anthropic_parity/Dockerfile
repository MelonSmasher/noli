# Build only with prepare_image.py after source review. No target binary is copied.
# The preparer verifies immutable base image ID and pins every added .deb digest.
ARG BASE_IMAGE
FROM ${BASE_IMAGE}
USER root
ENV PYTHONDONTWRITEBYTECODE=1
COPY packages/ /oracle-packages/
COPY image-inputs.json image_inventory.py /oracle-preparation/
RUN dpkg -i /oracle-packages/libunwind8_1.6.2-3_amd64.deb /oracle-packages/strace_6.1-0.1_amd64.deb /oracle-packages/libxxhash0_0.8.1-1_amd64.deb /oracle-packages/libdbus-1-3_1.14.10-1~deb12u1_amd64.deb \
    && rm -rf /oracle-packages \
    && python3 -c 'from pathlib import Path; import re; p=Path("/etc/nsswitch.conf"); text,count=re.subn(r"(?m)^[ \t]*hosts:.*$", "hosts: files", p.read_text()); assert count==1, "one explicit hosts NSS policy required"; p.write_text(text)' \
    && python3 /oracle-preparation/image_inventory.py --prepared
ENTRYPOINT ["python3"]
