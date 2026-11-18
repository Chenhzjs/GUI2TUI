"""Opt-in v6 research accounting. Old v5 stop policy remains unchanged.

Every physical provider attempt must reserve and finish here, including retries.
No HTTP client, credential, GUI operation, task selector or retry loop lives here.
"""
from paired_v5 import Ledger

VERSION = 'gui2tui.provider-retry-accounting.v6'
TRANSIENT_HTTP = (None, 408, 429, 500, 502, 503, 504)


class RetryLedger(Ledger):
    def __init__(self, limits, *, prior=None, manual_resume=False, max_unknown_retries=2,
                 expected_model='deepseek-flash', per_trial_input_limit=4_000_000):
        if type(max_unknown_retries) is not int or not 0 <= max_unknown_retries <= 2:
            raise ValueError('Only 0..2 consecutive unknown-response retries are supported')
        super().__init__(limits)
        self.max_unknown_retries = max_unknown_retries
        if not isinstance(expected_model,str) or not expected_model:
            raise ValueError('Freeze the expected response model before dispatch')
        self.expected_model = expected_model
        if type(per_trial_input_limit) is not int or per_trial_input_limit < 1:
            raise ValueError('Freeze a positive per-trial input ceiling')
        self.per_trial_input_limit = per_trial_input_limit
        self.trial_input = 0
        self.trial_identity = None
        self.consecutive_unknown = 0
        self.carried = None
        if prior is not None:
            if not manual_resume:
                raise ValueError('A prior stopped ledger requires explicit manual resume')
            for key in ('charged_input_tokens', 'charged_output_tokens'):
                if type(prior[key]) is not int or prior[key] < 0:
                    raise ValueError('Invalid carried token accounting')
            if prior['conservative_USD_envelope'] < 0:
                raise ValueError('Invalid carried money accounting')
            self.input = prior['charged_input_tokens']
            self.output = prior['charged_output_tokens']
            self.usd = prior['conservative_USD_envelope']
            self.response_model = prior['response_model']
            self.carried = {k: prior[k] for k in ('charged_input_tokens', 'charged_output_tokens',
                                                'conservative_USD_envelope', 'stop')}

    def begin_trial(self, identity):
        self.trial_identity, self.trial_input = identity, 0

    def reserve(self, output):
        from jev_anything.tui import BudgetExceeded
        self.last_reservation_scope = 'global'
        reservation = super().reserve(output)
        if self.trial_input + reservation['input'] > self.per_trial_input_limit:
            self.last_reservation_scope = 'trial'
            raise BudgetExceeded('Per-trial conservative input reservation ceiling; request not sent')
        self.last_reservation_scope = None
        return reservation

    def finish(self, reservation, usage, model, meta):
        previous_stop = self.stop
        super().finish(reservation, usage, model, meta)
        if isinstance(model,str) and model and model != self.expected_model:
            self.stop = 'provider_response_model_changed'
        call = self.calls[-1]
        self.trial_input += call['charged_input']
        transient_without_usage = (not call['usage_known'] and not usage and not model
                                   and meta.get('HTTP_status') in TRANSIENT_HTTP)
        if transient_without_usage:
            self.consecutive_unknown += 1
            if previous_stop is None and self.consecutive_unknown <= self.max_unknown_retries:
                # Keep the full charge. Only permission for another reservation
                # changes; model/usage anomalies in an actual response still stop.
                self.stop = None
            elif previous_stop is None:
                self.stop = 'consecutive_unknown_provider_attempts_exhausted'
        elif call['usage_known']:
            self.consecutive_unknown = 0
        call.update(accounting_version=VERSION, consecutive_unknown=self.consecutive_unknown,
                    retry_reservation_permitted=self.stop is None,
                    unknown_charge_released=False)
        return self.stop is None

    def value(self):
        return {**super().value(), 'accounting_version': VERSION, 'carried': self.carried,
                'expected_model': self.expected_model,
                'per_trial_input_limit': self.per_trial_input_limit,
                'trial_identity': self.trial_identity, 'trial_input_charged': self.trial_input,
                'max_unknown_retries': self.max_unknown_retries,
                'consecutive_unknown': self.consecutive_unknown,
                'unknown_reservations_released': False}
