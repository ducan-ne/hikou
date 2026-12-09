FROM specific-bash-version

# Write helpful comments to root's bashrc instead of copying a file
RUN touch /root/.bashrc && \
printf '%s\n' \
'alias ll="ls -alF"' \
'export HISTTIMEFORMAT="%F %T  "' \
'enable hikou 2>/dev/null || enable -f /libhikou.so hikou' \
>> /root/.bashrc

RUN /bin/bash --version

COPY --from=built-artifact /libhikou.so /
COPY tests/focus_report_handoff.py /

RUN script -q -c "/bin/bash -i -c \"hikou --version && echo 'SUCCESS: Test completed'\"" /dev/null
RUN python3 /focus_report_handoff.py --bash /bin/bash --hikou /libhikou.so
