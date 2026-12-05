import * as cdk from 'aws-cdk-lib';
import { aws_budgets as budgets, aws_cloudwatch as cw, aws_cloudwatch_actions as alarms,
  aws_events as events, aws_events_targets as targets, aws_iam as iam, aws_lambda as lambda,
  aws_logs as logs, aws_s3 as s3, aws_scheduler as scheduler, aws_sns as sns, aws_sns_subscriptions as subscriptions } from 'aws-cdk-lib';
import { readFileSync } from 'fs';
import { join } from 'path';

export function testBoxBudget(stack: cdk.Stack, bucket: s3.Bucket, guest: iam.Role,
  templates: Record<string, string>) {
  const address = new cdk.CfnParameter(stack, 'AlertEmail', { type: 'String', noEcho: true,
    allowedPattern: '[^ @]+@[^ @]+\\.[^ @]+', description: 'Address that confirms the budget alert subscription' });
  const operator = new cdk.CfnParameter(stack, 'OperatorArn', { type: 'String',
    description: 'IAM principal allowed to assume the restricted test launcher role' });
  const tagReader = new cdk.CfnParameter(stack, 'TagReaderRoleArn', {type: 'String', default: '',
    description: 'Optional billing-account role with ce:ListCostAllocationTags for an organization member'});
  const first = new cdk.CfnParameter(stack, 'FirstBillingMonth', {type: 'String',
    allowedPattern: '[0-9]{4}-(0[1-9]|1[0-2])', description: 'First of the two funded UTC calendar months (YYYY-MM)'});
  const email = new sns.Topic(stack, 'BudgetMail');
  email.addSubscription(new subscriptions.EmailSubscription(address.valueAsString));
  const budgetName = 'polis-test-boxes-actual';
  const code = lambda.Code.fromInline(readFileSync(join(__dirname, '../deploy/quiet-box/control/guard.py'), 'utf8'));
  function fn(id: string, handler: string, env: Record<string, string>) {
    return new lambda.Function(stack, id, { code, handler: 'index.' + handler, runtime: lambda.Runtime.PYTHON_3_13,
      logGroup: new logs.LogGroup(stack, id + 'Logs', {retention: logs.RetentionDays.ONE_WEEK,
        removalPolicy: cdk.RemovalPolicy.DESTROY}), timeout: cdk.Duration.seconds(120), environment: env });
  }
  function allow(principal: iam.IRole, actions: string[], resources: string[], conditions?: Record<string, any>) {
    principal.addToPrincipalPolicy(new iam.PolicyStatement({ actions, resources, conditions }));
  }
  const common = { ACCOUNT: stack.account, BUDGET: budgetName };
  const expiry = fn('SpotExpiry', 'expire', {});
  const group = new scheduler.CfnScheduleGroup(stack, 'Expirations');
  const expiryRole = new iam.Role(stack, 'InvokeExpiry', {assumedBy: new iam.ServicePrincipal('scheduler.amazonaws.com')});
  expiry.grantInvoke(expiryRole);
  const broker = fn('Admission', 'broker', { ...common, ...templates, TAG_READER: tagReader.valueAsString, FIRST_MONTH: first.valueAsString, EMAIL_TOPIC: email.topicArn, ALERT_EMAIL: address.valueAsString, SCHEDULE_GROUP: group.ref,
    EXPIRY: expiry.functionArn, EXPIRY_ROLE: expiryRole.roleArn, BUCKET: bucket.bucketName });
  const watcher = fn('BudgetStop', 'watch', { ...common, BROKER: broker.functionName, BUCKET: bucket.bucketName, EMAIL_TOPIC: email.topicArn });
  const mailer = fn('BudgetMessages', 'alert', { EMAIL_TOPIC: email.topicArn });
  email.grantPublish(mailer);
  email.grantPublish(watcher);
  allow(watcher.role!, ['s3:ListBucket'], [bucket.bucketArn]);
  allow(watcher.role!, ['s3:GetObject', 's3:PutObject'], [bucket.arnForObjects('admission/*/pace-*')]);
  for (const f of [broker, watcher]) {
    allow(f.role!, ['budgets:ViewBudget'], [`arn:${stack.partition}:budgets::${stack.account}:budget/${budgetName}`]);
  }
  const readBilling = new iam.CfnPolicy(stack, 'AssumeTagReader', {policyName: 'ReadCostTagActivation',
    roles: [broker.role!.roleName], policyDocument: {Version: '2012-10-17', Statement: [
      {Effect: 'Allow', Action: 'sts:AssumeRole', Resource: tagReader.valueAsString}]}});
  readBilling.cfnOptions.condition = new cdk.CfnCondition(stack, 'ExternalBilling', {
    expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(tagReader.valueAsString, ''))});
  allow(broker.role!, ['ce:ListCostAllocationTags'], ['*']);
  allow(broker.role!, ['sns:ListSubscriptionsByTopic'], [email.topicArn]);
  allow(broker.role!, ['s3:GetObject', 's3:PutObject'], [bucket.arnForObjects('admission/*')]);
  allow(broker.role!, ['s3:ListBucket'], [bucket.bucketArn]);
  allow(broker.role!, ['ec2:DescribeFleets', 'ec2:DescribeInstances'], ['*']);
  allow(broker.role!, ['ec2:CreateFleet', 'ec2:RunInstances', 'ec2:CreateTags'], ['*'],
    { StringEquals: { 'aws:RequestedRegion': stack.region } });
  guest.grantPassRole(broker.role!);
  expiryRole.grantPassRole(broker.role!);
  allow(broker.role!, ['scheduler:CreateSchedule'], [stack.formatArn({service: 'scheduler', resource: 'schedule',
    resourceName: group.ref + '/test-box-*'})]);
  allow(watcher.role!, ['lambda:GetFunctionConcurrency', 'lambda:PutFunctionConcurrency'], [broker.functionArn]);
  allow(watcher.role!, ['ec2:DescribeInstances', 'ec2:DescribeFleets'], ['*']);
  const resources = (type: string) => stack.formatArn({service: 'ec2', resource: type, resourceName: '*'});
  const tagged = { StringEquals: { 'ec2:ResourceTag/Purpose': 'polis-quiet-timing' } };
  allow(expiry.role!, ['ec2:DescribeInstances'], ['*']);
  allow(expiry.role!, ['ec2:TerminateInstances'], [resources('instance')], tagged);
  allow(watcher.role!, ['ec2:TerminateInstances'], [resources('instance')], tagged);
  allow(watcher.role!, ['ec2:DeleteFleets'], [resources('fleet')], tagged);
  new events.Rule(stack, 'WatchBudget', {schedule: events.Schedule.rate(cdk.Duration.minutes(5)),
    targets: [new targets.LambdaFunction(watcher)]});
  for (const f of [watcher, mailer, expiry]) {
    new cw.Alarm(stack, f.node.id + 'Errors', {metric: f.metricErrors({period: cdk.Duration.minutes(5)}),
      threshold: 1, evaluationPeriods: 1, comparisonOperator: cw.ComparisonOperator.GREATER_THAN_OR_EQUAL_TO_THRESHOLD,
      treatMissingData: cw.TreatMissingData.NOT_BREACHING}).addAlarmAction(new alarms.SnsAction(email));
  }
  // Separate budgets stay within CloudFormation's five-notification limit.
  for (const mode of ['actual', 'forecast']) {
    const name = 'polis-test-boxes-' + mode;
    const policies: cdk.CfnResource[] = [];
    const notifications = [50, 75, 90].map(pct => {
      const topic = new sns.Topic(stack, 'Notice' + mode + pct, {topicName: name + '-' + pct});
      topic.addSubscription(new subscriptions.LambdaSubscription(mailer));
      const policy = new sns.TopicPolicy(stack, 'AllowBudget' + mode + pct, {topics: [topic]});
      policy.document.addStatements(new iam.PolicyStatement({principals: [new iam.ServicePrincipal('budgets.amazonaws.com')],
        actions: ['sns:Publish'], resources: [topic.topicArn], conditions: {StringEquals: {'aws:SourceAccount': stack.account},
          ArnLike: {'aws:SourceArn': `arn:${stack.partition}:budgets::${stack.account}:*`}}}));
      policies.push(policy.node.defaultChild as cdk.CfnResource);
      return {notification: {notificationType: mode === 'actual' ? 'ACTUAL' : 'FORECASTED',
        comparisonOperator: 'GREATER_THAN', thresholdType: 'PERCENTAGE', threshold: pct},
        subscribers: [{subscriptionType: 'SNS', address: topic.topicArn}]};
    });
    const budget = new budgets.CfnBudget(stack, 'Budget' + mode, {budget: {budgetName: name, budgetType: 'COST',
      timeUnit: 'MONTHLY', budgetLimit: {unit: 'USD', amount: 500}, costFilters: {TagKeyValue: ['user:Purpose$polis-quiet-timing']},
      costTypes: {includeCredit: false, includeRefund: false, useBlended: false}}, notificationsWithSubscribers: notifications});
    policies.forEach(policy => budget.addDependency(policy));
    if (mode === 'actual') {
      // The billing service can also cut off capacity while the sweep function is unavailable.
      const deny = new iam.ManagedPolicy(stack, 'DenyCapacity', {statements: [new iam.PolicyStatement({
        effect: iam.Effect.DENY, actions: ['ec2:RunInstances', 'ec2:CreateFleet', 'ec2:StartInstances'], resources: ['*']})]});
      const executor = new iam.Role(stack, 'BudgetActionRole', {assumedBy: new iam.ServicePrincipal('budgets.amazonaws.com',
        {conditions: {StringEquals: {'aws:SourceAccount': stack.account},
          ArnLike: {'aws:SourceArn': `arn:${stack.partition}:budgets::${stack.account}:*`}}})});
      const permission = new iam.Policy(stack, 'ApplyCapacityDeny', {roles: [executor], statements: [
        new iam.PolicyStatement({actions: ['iam:AttachRolePolicy', 'iam:DetachRolePolicy'], resources: [broker.role!.roleArn],
          conditions: {ArnEquals: {'iam:PolicyARN': deny.managedPolicyArn}}}),
        new iam.PolicyStatement({actions: ['iam:ListAttachedRolePolicies', 'iam:GetRole'], resources: [broker.role!.roleArn]}),
        new iam.PolicyStatement({actions: ['iam:GetPolicy', 'iam:GetPolicyVersion'], resources: [deny.managedPolicyArn]}),
      ]});
      const action = new budgets.CfnBudgetsAction(stack, 'BlockCapacity', {budgetName: name,
        actionThreshold: {value: 100, type: 'PERCENTAGE'}, actionType: 'APPLY_IAM_POLICY', approvalModel: 'AUTOMATIC',
        definition: {iamActionDefinition: {policyArn: deny.managedPolicyArn, roles: [broker.role!.roleName]}},
        executionRoleArn: executor.roleArn, notificationType: 'ACTUAL',
        subscribers: [{type: 'EMAIL', address: address.valueAsString}]});
      action.addDependency(budget);
      action.node.addDependency(permission);
    }
  }
  const launcher = new iam.Role(stack, 'Launcher', {assumedBy: new iam.ArnPrincipal(operator.valueAsString)});
  broker.grantInvoke(launcher);
  allow(launcher, ['cloudformation:DescribeStacks'], [stack.stackId]);
  allow(launcher, ['s3:PutObject'], [bucket.arnForObjects('inputs/*')]);
  allow(launcher, ['s3:GetObject'], [bucket.arnForObjects('results/*')]);
  allow(launcher, ['s3:ListBucket'], [bucket.bucketArn]);
  allow(launcher, ['ec2:DescribeFleets', 'ec2:DescribeFleetInstances', 'ec2:DescribeInstances', 'ec2:GetConsoleOutput'], ['*']);
  allow(launcher, ['ec2:TerminateInstances'], [resources('instance')], tagged);
  allow(launcher, ['ec2:DeleteFleets'], [resources('fleet')], tagged);
  new cdk.CfnOutput(stack, 'Broker', {value: broker.functionName});
  new cdk.CfnOutput(stack, 'AdmissionRole', {value: broker.role!.roleArn});
  new cdk.CfnOutput(stack, 'MailTopic', {value: email.topicArn});
  new cdk.CfnOutput(stack, 'LauncherRole', {value: launcher.roleArn});
  new cdk.CfnOutput(stack, 'WatchFunction', {value: watcher.functionName});
}
